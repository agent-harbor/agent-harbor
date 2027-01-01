## Agent Harbor REST Service — Purpose and Specification

<!-- cspell:words unenroll underutilization readbacks shuold prefilter autoc WCALL Referer -->
<!-- cspell:ignore Awork -->

### Purpose

- **Central orchestration**: Provide a network API to create and manage isolated agent coding sessions on demand, aligned with the filesystem snapshot model described in [FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md).
- **On‑prem/private cloud ready**: Designed for enterprises running self‑managed clusters or single hosts.
- **UI consumers**: Back the WebUI and TUI dashboards; enable custom internal portals and automations.
- **Uniform abstraction**: Normalize differences between agents (Claude Code, OpenHands, Copilot, etc.), runtimes (devcontainer/local), and snapshot providers (ZFS/Btrfs/Overlay/copy).

### Non‑Goals

- Replace VCS or CI systems.
- Store long‑term artifacts or act as a package registry.
- Provide full IDE functionality; instead, expose launch hooks and connection info.

### Architecture Overview

- **API Server**: Exposes REST + SSE/WebSocket endpoints to localhost only by default. Optionally persists state in a database. Also known as the server (same code path as `ah server`).
- **WebUI Integration**: When launched via `ah webui`, the SSR server acts as a proxy for all `/api/v1/*` requests, forwarding them to the server. This enables the SSR server to implement user access policies and security controls. The daemon runs either as an in-process component (local mode) or as a subprocess/sidecar.
- **Executors**: One or many worker processes/hosts that provision workspaces and run agents.
- **Workspace provisioning**: Uses AgentHarborFS branches when available; can orchestrate devcontainers.
- **Transport**: JSON over HTTPS; events over SSE (preferred) and WebSocket (optional).
- **Identity & Access**: API Keys, OIDC/JWT, optional mTLS; project‑scoped RBAC.
- **Observability**: Structured logs, metrics, traces; per‑session logs streaming.

#### Where session data lives — and how the server reaches it

Sessions split into two locations of state, and clients should not
need to know which is which:

- **Server-owned state** — durable session metadata, recording events
  (`events.ahr`), task DAG, branch registry, AgentHarborFS snapshot CAS for
  branches that were _captured_ server-side. Held in the API
  server's database / blob store.
- **Executor-owned state** — the live workspace filesystem, the
  in-progress git working tree, AgentHarborFS branches whose head is still
  being mutated by the agent, command-trace / PTY streams that have
  not yet been finalized. Held only on the executor that runs the
  session.

Two classes of requests cross this split, and they take _different
routes over the same enrollment channel_ (see [§"The enrollment
channel"](#the-enrollment-channel-server--executor) below):

1. **Push (executor → server, low latency, write-only).** Events as
   they happen — recording append, milestone updates, status
   transitions, agent output frames. These are produced inside the
   executor and pushed into the server's persistent log so they
   survive executor restarts and are queryable after the session
   ends. Push uses the long-lived enrollment connection; the executor
   never accepts inbound connections from the server for this.
2. **Pull (server → executor, on demand, read-mostly).** Queries that
   must read the live workspace — `/sessions/{id}/diff`,
   `/diff/{path}`, `/files/...`, branch status, branch diff, branch
   file read/write, live log/event tails. These are issued by REST
   clients against the server; the server forwards them as RPC calls
   over the enrollment channel to the executor, awaits the response,
   and serializes the reply into the standard REST shape.

Managed VM and devcontainer executors are ephemeral, but terminal session
inspection is not. Before tearing down such an executor after a terminal
launch result, the owning server MUST pull the final session diff, changed-file
metadata, each per-file diff, and each non-deleted changed file body. It MUST
validate and persist that data as one bounded, tenant-scoped server-owned
inspection bundle before removing executor routes or destroying the runtime.
The canonical remote child session id and every parent recording alias still
bound to that exact child resolve to the same bundle. Rebound aliases are never
captured or removed by the completing child.

Terminal inspection bundles MUST survive a server restart and MUST preserve the
normal REST redaction/share policy and ranged-file response semantics. Payloads
with unsafe paths, inconsistent identities or file statistics, invalid base64,
invalid content headers, too many files, or excessive individual/aggregate
content or diff sizes cannot publish a partially validated bundle. The remote
executor-RPC phase has a bounded deadline; any timeout or capture/publication
error fails closed but MUST NOT prevent the subsequent runtime teardown. Once a
validated filesystem publication starts, the server awaits it to completion so
request cancellation cannot leave a writer publishing after route cleanup.
Fresh failed captures leave unreadable reservation markers, while a failed
same-child retry retains its last complete bundle. Storage is retained with the
session metadata and reclaimed
when its final canonical/parent session alias is explicitly deleted. Lookups
are keyed by both authenticated tenant and session alias and fail closed on
corruption or an unavailable requested snapshot. Live route bindings always
take precedence over durable aliases, including for explicit snapshot queries;
parent rebinding invalidates the superseded durable alias before replacement
capture. Filesystem I/O, hashing, serialization/deserialization, body decoding,
redaction, and durable response construction run outside asynchronous request
workers. Store files and private directory leaves reject symlink substitution,
and the next mutation sweeps crash-left temporary files and unreferenced
bundles.

Publication is crash-consistent per alias but is not a transaction spanning the
canonical child and all parent aliases, so a crash may leave only a subset of
those aliases readable. Fresh failed-capture reservation markers currently have
no TTL. Orphan/temp reconciliation runs on the next durable-store mutation, not
at server startup or on a background schedule; a server that performs no later
mutation will retain that residue until an external or future reconciler runs.

Endpoints under `/api/v1/sessions/{id}/...` MUST behave identically
regardless of which side ultimately produces the answer. The server
is responsible for the routing, not the client:

1. If the answer is fully present in server-owned state (already
   appended recording bytes, finalized snapshots, registered
   branches), the server responds directly from its database.
2. Otherwise the server forwards a pull RPC over the enrollment
   channel and returns the executor's response, translated into the
   REST shape.
3. If the executor is unreachable before a terminal inspection bundle was
   captured (enrollment connection broken, VM stopped, executor crashed), the
   server responds with `503 Service
Unavailable` and a machine-readable
   `{ "code": "executor_unreachable", "executor": ... }` body so
   clients can distinguish a "not yet captured" from a "cannot reach
   the live data" condition.

This applies to (at minimum): `/sessions/{id}/diff`,
`/sessions/{id}/diff/{path}`, `/sessions/{id}/files/...`,
`/sessions/{id}/logs?live=true`, `/sessions/{id}/events` SSE (live
tail), `/agentharborfs/branches/{id}/status`,
`/agentharborfs/branches/{id}/diff`, `/agentharborfs/branches/{id}/files/...`,
and any future endpoint whose data can be produced only by the live
workspace.

#### Hot-path performance architecture

The hub's common operations are those of a chat server: it receives events on
topics (sessions), fans them out to a changing set of subscribers, and gives
late joiners the history they missed. This section holds the requirement that
those operations are fast, the architecture that follows from it, and the
targets they are measured against. The audit and the plan are in
[`milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`](../../milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org).

##### HPA-REQ1: The hub's hot paths have superb performance, from in-memory state for active sessions `[status:approved]`

Operator requirement (2026-11-24), verbatim: "I've tried to interact with the hub
as currently deployed on macbook-2012 and it feels very sluggish. I think we
should do a general audit of the algorithms being involved on the common paths
of receiving session data, loading a session, following a session, etc, listing
running sessions, etc. These are the operations of the hub that must work with
superb performance. In the end of the day, the hub is just a glorified chat
server IMO. It receives events associated with certain topics and it fans them
out to a changing set of subscribers to these topics. All of these hot paths
should work with in-memory representations for sessions that are still active.
This is because the number of active sessions is naturally bounded by the LLM
costs. Techniques for making chat servers fast should translate directly to the
hub's performance architecture. Chat servers also need to deliver history to
late joiners, so even our persistent AHR files and database designs can be
evaluated against the design of proven efficient chat server designs."

Stated as an outcome: the hot paths are

1. **ingest**: a recording append (`POST /sessions/{id}/recording/append`, the
   QUIC recording ingest) and the other pushes of session data;
2. **load**: a late joiner's history of a session (`GET /sessions/{id}`,
   `/sessions/{id}/events/history`, `/sessions/{id}/recording/{history,seek,moments,keyframes}`,
   `/sessions/{id}/timeline`);
3. **follow**: the live fan-out of a session's events to its subscribers
   (`/sessions/{id}/events` SSE, `/sessions/{id}/watch`, `/s/{session_id}`);
4. **list**: the running sessions, and the session list and inbox the WebUI and
   the CLI poll (`GET /sessions`, `GET /inbox`, `/session-lifecycle/events`);
5. **daemon streams**: the hub's work for the daemons' and executors' long-lived
   streams (`/daemon-channel`, presence, routing, fleet inbox and claims).

Each of them works from an in-memory representation of the sessions that are
still active, and none of them costs more as the hub's history grows. The cost
of a hot-path request grows only with what it returns (the events delivered, the
rows listed). The hub's total work at a steady workload is proportional to the
data it receives and delivers, not to the number of requests that poll it, the
size of its databases or the length of a recording. Measured against the
targets of HPA-REQ2, on the reference workload, by the load harness of
HPA-REQ3.

##### The architecture that follows from it

These are the chat-server designs HPA-REQ1 asks the hub to be evaluated
against. Each names the rule a hot-path change is reviewed against.

- **A topic per active session, held in memory.** An active session has one
  in-memory entry in a sharded map (no registry-wide lock), created on its
  first event and evicted a bounded time after it ends. The entry holds the
  session's live metadata (status, title, activity state, counters), its
  broadcast channel, its ring buffer of recent events, its recording writer, and
  the byte offset of its last durable event. The roster of active sessions
  (what `GET /sessions?status=running` and the inbox read) is these entries; it
  is answered without a database query.
- **Fan-out per topic, serialized once.** An accepted event is encoded once (the
  SSE frame bytes, shared as `Bytes`) and published to the session's own
  broadcast channel. A subscriber never takes a lock shared with another
  session or with the ingest path, and the publisher never waits for a
  subscriber.
- **Slow consumers are dropped, not waited for.** Every subscriber has a bounded
  queue. A subscriber that falls behind by more than the ring buffer holds is
  told so (a `lagged` event with the sequence number it has reached) and
  resumes from history; it never makes the publisher or another subscriber
  wait, and the hub never buffers more than the bound for it.
- **Late joiners: a ring buffer for the recent past, the log plus an index for
  the rest.** A subscriber names the last sequence number it holds (SSE
  `Last-Event-ID`). Events still in the session's ring buffer are delivered from
  memory. Older history is read from the append-only recording through a
  sequence-to-offset index (the AHR block index, or one kept beside it), so a
  page of history costs the page, never a decode from the start of the
  recording. The handover from history to live has no gap and no duplicate: the
  subscriber is registered on the channel before the history read starts, and
  events are de-duplicated by sequence number.

  _Amendment (proposed by the FES-M2 driver 2026-11-28, awaiting the
  operator's approval):_ on `GET /api/v1/sessions/{id}/events`:
  - **Every timeline frame carries an id.** Live or replayed, each event
    of the session's timeline carries its sequence number as its SSE `id`,
    the first included.
  - **Live and replay agree.** An event has the same number in both, so a
    reader that followed a session live and one that replays it after its
    end hold the same events, numbered the same way.
  - **Event order.** The replay is in event order, the order the session's
    store recorded them, not sorted by `timestamp`, so an event with a
    coarser timestamp (whole seconds) is not moved ahead of events
    recorded before it.
  - **Derived state is unnumbered.** Frames such as the prevented-halts
    publication and `cache_warmth` carry no `id` and take no number, as
    their own specs say.
  - **Resume.** `Last-Event-ID` (or `?after=`) naming `n` delivers `n+1`
    onward, with nothing at or before `n` sent again.
  - **Unchanged.** The task stream (`/tasks/{id}/events`) still merges its
    sessions' events by timestamp.

- **Write batching and group commit.** Appends are acknowledged after they are
  in the session's writer and the write-ahead order is fixed. Durable writes
  (file `fsync`, database commits of derived state such as summaries and the
  session index) are batched per writer on a short timer or size threshold, not
  made once per append and never inside a request's critical section.
  Derived state is maintained incrementally from the event stream, never by
  re-reading the recording. The hub's SQLite keeps `synchronous=FULL`: the
  operator's decision (2026-11-24), verbatim: "Let's try batching first and
  reassess". `synchronous=NORMAL` is reconsidered only with measurements taken
  after batching.
- **The async workers never block.** No hot-path handler does file I/O,
  compression or decompression, SQLite or SQLCipher work, hashing, or any lock
  that is held across such work, on a Tokio worker. Such work runs on a bounded
  blocking pool or a dedicated task per writer, behind a queue whose depth is
  bounded (backpressure answers `503` with `Retry-After`, never by stalling
  the accept loop). A synchronous lock is never held across `.await` or
  across blocking work.
- **The persistent format serves the hot paths.** Appending to an AHR recording
  costs the appended bytes: the open block's state is kept in memory by the
  active session's writer, so the tail is recovered (decompressed) at most once
  per writer, off the async workers. Brotli level and block size are chosen so
  that compressing a block costs a bounded time on the reference hardware and a
  history page decodes at most one block more than it returns.
- **History queries are indexed, paginated, and kept off the hot paths.** The
  session list, search and inbox read history through indexes and keyset
  pagination with a bounded page size. No hot path scans a table whose size
  grows with history, and no polled endpoint reads a recording file.
- **Push, not poll.** The WebUI and the CLI learn of changes to the session list
  and the inbox from an event stream (the session-lifecycle feed and the
  inbox stream), and fall back to polling only at a rate that costs the hub a
  bounded amount at the reference workload.
- **Every request and job is timed.** The hub logs each request's route,
  status and duration, and each background job's name and duration, at a
  level that is on by default for requests slower than their target, and it
  exports per-route latency histograms
  ([Fleet-Observability.md](../Fleet-Observability.md)).
- **The account limits are read from an in-memory view.** `GET
/api/v1/account-limits` and `GET /api/v1/account-limits/{account_id}` read
  the stored part of an organization's accounts from a view held in memory.
  A poll that finds nothing written issues no statement on the request path
  and is answered from memory (the Poll target of HPA-REQ2). The view's
  freshness checks run in the background. Writes keep the view current:
  - **Targeted rebuilds.** Every write through the account-limit store sends
    a change notice naming the organization and the accounts written. The
    next read of that organization waits for one rebuild, which reads the
    small organization-wide tables again and the history of the written
    accounts only; reads that arrive during it share it. A background
    rebuild (for another connection's write) holds no lock a read waits
    for, and its reading is installed only when no newer view was installed
    meanwhile.
  - **Another connection's writes.** On SQLite, at most every 5 s, a read
    starts one freshness probe in the background, on the view's own
    read-only connection (keyed like the pools, no statement logged). The
    probe reads a fingerprint of the account-limit tables only: per table
    its row count and the sum of its rows' `updated_at_ms`, and the newest
    history row's `rowid`. It does not read `PRAGMA data_version`, which
    moves with every commit to the file. When the fingerprint has moved and
    no notice of this process's writes explains it (the notices are read
    once, then again after 250 ms), the next read of each organization
    starts a background rebuild, at most one per organization every 5 s. On
    PostgreSQL, the account-limit change watcher
    ([Account-Limits-Dashboard.md](../Account-Limits-Dashboard.md) § REST
    API, "Change detection for SSE") compares a digest of the tables' row
    versions every 1 s, and its notice starts the background rebuild, at
    most one per organization every 10 s. With `R` the duration of one
    rebuild (`ah_hub_account_limits_view_rebuild_seconds`), another
    connection's write is therefore served, on a hub that is being read,
    within about 5.3 s + 2 × `R` on SQLite and within about 11 s + 2 × `R`
    on PostgreSQL.
  - **The maximum age.** The first read of an organization whose last full
    rebuild is more than 10 min old starts a full rebuild in the background,
    as the probe's rebuilds start: that read is served the current view at
    once, not held for it, and the reads after the rebuild installs see
    every write committed before it began. An organization nobody reads is
    rebuilt on its next read. This bounds the writes neither fingerprint
    shows: an UPDATE by another connection that writes the `updated_at_ms`
    a row already had; on PostgreSQL, any write to the history alone, which
    the digest does not cover; and history pruning, which removes rows the
    view may hold. Pruning also announces the accounts whose history it
    thinned, so on this process their next read waits for their rebuild,
    like any other write. The history's `local_seq` renumbering moves no
    fingerprint and needs no rebuild: the view does not read `local_seq`.
  - **The bounded wait and the stale serve.** A read waits at most 2 s for
    the view to take this process's writes it must see. Past that, it serves
    the view it has without them, and the hub counts it in
    `ah_hub_account_limits_view_stale_serves_total`. A saturated pool or a
    stream of writes cannot hold a read longer. A rebuild that fails keeps
    the previous view.
  - **The first view.** An organization with no view yet waits at most 30 s
    for its first one. Past that, the read answers `503` with
    `Retry-After: 5` and the problem type `account-limits-view-not-ready`,
    so a client can tell it from other `503`s and retry it. It is a
    hub-side error: the store did not answer within 30 s.

  The view is observed through `ah_hub_account_limits_view_wait_seconds`
  (histogram, no labels: a read's wait),
  `ah_hub_account_limits_view_rebuild_seconds{kind}` (histogram: a rebuild's
  duration, `R` above),
  `ah_hub_account_limits_view_rebuilds_total{kind}` (counter; `full`,
  `targeted`, `discarded`, `max_age`),
  `ah_hub_account_limits_view_probes_total{result}` (counter; `unchanged`,
  `explained`, `external`, `failed`) and
  `ah_hub_account_limits_view_stale_serves_total` (counter, no labels).

##### HPA-REQ2: Measurable targets for the hot paths `[status:approved]`

Approved by the operator on 2026-11-24 as proposed (relayed by
agent-upgrades). Targets are measured on the **reference hardware** (a 4-core 2012-class x86-64 laptop, 16 GB RAM, SATA SSD, as
macbook-2012, sharing the host with an LLM proxy) under the **reference
workload**, shaped after macbook-2012's production on 2026-11-24:

| Reference workload                 | Value                                                                                      | Production reading (2026-11-24)                 |
| ---------------------------------- | ------------------------------------------------------------------------------------------ | ----------------------------------------------- |
| Active sessions `N`                | 100 (recordings written to in the last hour)                                               | 98                                              |
| Sessions appending at once         | 20, each 1–16 KB/s, bursts to 256 KB/s; aggregate 50 KB/s                                  | 13, 37 KB/s aggregate, 15.7 KB/s max            |
| Recording sizes of active sessions | p50 1 MB, p90 6 MB, one of 600 MB                                                          | p50 0.6 MB, p90 5.5 MB, max 562 MB              |
| Historical sessions `H`            | 20,000 recordings, 45 GB; databases of 40 GB each                                          | 18,750 recordings, 43.9 GB; 41.9 GB and 40.0 GB |
| Subscribers `M`                    | 50 live followers (WebUI and CLI), 10 late joiners a minute                                | (no per-route data: the hub logs no requests)   |
| Long-lived connections             | 350 (daemons, executors, followers)                                                        | 322 established                                 |
| Pollers                            | 20 WebUI clients and 30 CLIs polling the session list and inbox at their default intervals | (no per-route data)                             |

| Target                                                                              | p50     | p99      | Notes                                                                                |
| ----------------------------------------------------------------------------------- | ------- | -------- | ------------------------------------------------------------------------------------ |
| **Append**: `recording/append` of ≤ 64 KB, request received → `2xx` sent            | ≤ 2 ms  | ≤ 10 ms  | p99.9 ≤ 50 ms, including the first append after a hub restart's recovery is ≤ 250 ms |
| **Fan-out**: append accepted → frame written to every live subscriber's socket      | ≤ 5 ms  | ≤ 20 ms  | at `M` = 50 on one session, and spread over `N`                                      |
| **Follow, first event**: subscribe (SSE request received) → first event written     | ≤ 10 ms | ≤ 50 ms  | independent of the recording's size, up to the 600 MB one                            |
| **Load, recent**: a late joiner's last 500 events (or the ring buffer)              | ≤ 20 ms | ≤ 100 ms | independent of the recording's size                                                  |
| **Load, older history**: a page of 500 events at any offset                         | ≤ 50 ms | ≤ 200 ms | independent of the offset and the recording's size                                   |
| **List running**: `GET /sessions` for the running sessions                          | ≤ 5 ms  | ≤ 20 ms  | independent of `H`                                                                   |
| **List history page**: `GET /sessions` page of 50, any filter the WebUI uses        | ≤ 20 ms | ≤ 100 ms | independent of `H` up to 10× the reference                                           |
| **Inbox**: `GET /inbox`                                                             | ≤ 10 ms | ≤ 50 ms  |                                                                                      |
| **Daemon stream message** (heartbeat, presence, channel answer), received → applied | ≤ 2 ms  | ≤ 10 ms  |                                                                                      |

And the whole-hub targets, at the reference workload, sustained for an hour:

| Whole-hub target                                                                | Value                                  | Production reading (2026-11-24)                                                                        |
| ------------------------------------------------------------------------------- | -------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| CPU                                                                             | ≤ 0.5 core average                     | 3.3 cores average over the hub's first hour (5 Tokio workers at 31–50 %, 12 SQLite threads at 10–17 %) |
| Bytes read (syscalls) per byte ingested                                         | ≤ 10                                   | ≈ 1,400 (189 GB read, ≈ 0.13 GB ingested, in 63 minutes)                                               |
| Longest time a Tokio worker is busy without yielding                            | ≤ 10 ms (p99.9), never ≥ 100 ms        | stalls of seconds to minutes (2026-11-23/24 captures)                                                  |
| Listen-queue overflow                                                           | never                                  | Recv-Q 129/128 during stalls                                                                           |
| Resident memory                                                                 | ≤ 1.5 GB steady, no swing above 512 MB | 2–6 GB, 4.9 GB at the reading                                                                          |
| Any hot-path p99 during a background job (compaction, migration, GC, summaries) | within its target                      | outages (SDS3, 2026-11-19 to 11-23)                                                                    |

The per-path latencies are what a chat server on this hardware reaches with
in-memory topics. The whole-hub targets are what makes them hold under load.
The production readings show the hub misses each by one to three orders of
magnitude today.

##### HPA-REQ3: A load harness measures the targets, before and after each change `☐ Proposed 2026-11-24`

A load harness (`bench/hub-hot-paths/`) starts a local hub, seeds it with a
history of the reference shape (scaled by a factor, 1.0 being the reference),
and replays the reference workload: `N` sessions appending AHR frames at
production-shaped rates, `M` SSE followers, late joiners, and the WebUI's and
the CLI's polls at their default intervals. It reports p50, p99 and p99.9 per
target of HPA-REQ2, the hub's CPU, bytes read and RSS, and the longest Tokio
worker busy period, as JSON and as a table. A request is measured by its
start; one still open when the run's drain ends counts as incomplete. The full
run is made on reference-class hardware before a change to a hot path lands.

A scaled-down run (factor 0.05, with a fleet daemon's upload shape) is part of
CI, gated against the stored baseline of the CI host; a run is compared only
with a baseline of the same workload and the same CPU frequency policy
(governor, turbo, frequency limits), which each run records. A path regresses when its p99 rises more than 25 %
over the baseline's, or when the requests it leaves incomplete, or that hit the load
generator's client timeout (`timed_out`, counted apart from errors), rise per
run by more than max(1, 10 %) over the baseline's (the counts jitter between
runs). Incomplete and timed-out requests are a property of today's hub (the
pathology this work tracks), so a first baseline is stored with them. A run in
which a gated path's error rate is over 1 % is never stored: that is a broken
harness or setup. (A path measured fewer than 50 times per run is not gated, on
its errors either.) An improvement (fewer incomplete or timed-out requests, a lower p99) never fails
and is reported as one. The baseline follows an improvement only through a
manual re-baselining (`workflow_dispatch` with `update_baseline`), never
automatically, so a lucky run never becomes the reference. Until this
requirement is approved the gate runs report-only: it stores the baseline and
publishes the table (step summary and artifact) and a `REGRESSION` line, but
does not fail the build. The repository variable `HUB_PERF_GATE=enforce` makes
it blocking.

##### HPA-REQ4: A steady-state CPU budget, held by continuous profiling `☐ Proposed 2026-11-30`

Asked for by the operator on 2026-11-30 (relayed by agent-upgrades). The hub is
a chat server: a connected client that does nothing costs almost nothing, and
the work a request does is proportional to what it returns, not to the hub's
history. HPA-REQ2's whole-hub CPU target (≤ 0.5 core at the reference
workload) is the sum; this budget is its parts, so a regression shows which
part grew. Each line is CPU time on the reference hardware, measured by the
load harness of HPA-REQ3 with only that dimension varied, and checked in
production from the continuous profiler.

| Budget line                                                                          | Value                         | What a chat server meets it with                                                                  |
| ------------------------------------------------------------------------------------ | ----------------------------- | ------------------------------------------------------------------------------------------------- |
| **Idle floor**: no clients, no sessions running, all timers and background jobs      | ≤ 0.01 core (1 %)             | timers that sleep; background work paced and done once                                            |
| **Idle followers**: per 1,000 connected SSE followers that receive nothing           | ≤ 0.02 core                   | a parked task per connection; keep-alive frames every ≥ 15 s                                      |
| **Idle long-lived connections**: per 1,000 daemon/executor channels between messages | ≤ 0.02 core                   | as above                                                                                          |
| **Append**: per appended event accepted (≤ 4 KB)                                     | ≤ 50 µs                       | one write, one in-memory topic update, no re-read                                                 |
| **Fan-out**: per event delivered to one live subscriber                              | ≤ 10 µs                       | the frame encoded once per event, written per socket                                              |
| **List running**: per `GET /sessions` for the running sessions                       | ≤ 0.5 ms                      | served from the roster in memory, `O(running)`                                                    |
| **List history page**: per page of 50                                                | ≤ 2 ms                        | an indexed keyset page, `O(page)`, never `O(history)`                                             |
| **Poll**: per account-limits, inbox or registration poll that finds nothing new      | ≤ 0.2 ms                      | answered from memory against a version the client already holds                                   |
| **Catch-up**: per follower that reconnects already at the head                       | ≤ 0.1 ms                      | the at-head fast path: no read of the store or the recording                                      |
| **Start-up**: from process start to every budget line above holding                  | ≤ 60 s at the reference shape | no eager rebuild of history; deploy-time work paced, live sessions first, the rest lazily on read |

At the reference workload these sum to well under HPA-REQ2's 0.5 core.
Production on 2026-11-30 (0.6.17, about 600 mostly idle clients) ran at
1.9–2.8 cores, throttled at its CPU quota: one to two orders of magnitude over.

**Process.** One hub-performance lane works from the hub's continuous profile
(the fleet monitoring host's profiler, the `agent-harbor-profile`
dashboard) in two phases:

1. _Continuous_, while any budget line is missed: rank the hub's self-time
   frames over a steady hour, file each unnecessary one as an issue with its
   frame and its share, fix the largest, re-rank after the fix lands, and
   repeat until every line holds.
2. _Scheduled_, once every line holds: a periodic flame-graph review, and one
   after every hub deploy, expecting new code to bring a regression now and
   then. Each finding is filed and fixed. A finding that breaks a budget line
   puts the lane back in phase 1 until the line holds again.

The switch is mechanical: the same harness numbers and production profile
decide it, not a judgment call.

**Format changes.** A change to a stored, derived format (a fold version, a
summary or wait-state schema) states which older versions stay readable. Rows
of those versions are resumed, not rebuilt. When a rebuild is unavoidable, it
is eager only for live sessions; ended and imported sessions are rebuilt
lazily, when someone lists or opens them, newest first, so a format change
costs nothing for the long tail nobody reads (PIN 25.3, 2026-11-30).

#### The enrollment channel (server ⇄ executor)

The bidirectional channel between server and executor is **the
enrollment connection** specified in
[Executor-Enrollment.md](../Executor-Enrollment.md). It is the
single authenticated transport for both push and pull traffic
between the two — for every executor, including local
Tart/Lima/QEMU/UTM VMs spawned by a developer's own `ah` daemon
and the third-party managed sandboxes described under
[§"Managed-agent-sandbox attach"](#managed-agent-sandbox-attach-the-third-executor-class)
below (where the transport is the same but the identity is a
long-lived attach token instead of a per-VM SVID). The REST API
does not maintain a parallel "loopback shortcut": the
operational overhead of the production path is dominated by
process startup, not by the transport, and a second code path
multiplies the attack surface that has to be reviewed for every
endpoint touching executor-resident data. **One path, used
everywhere.**

In its standard form
([Executor-Enrollment.md §4](../Executor-Enrollment.md#4-transport-layer-executor--server)):

- The executor opens **one egress QUIC connection** to the server
  on `udp/443`, mutually authenticated with SPIFFE SVIDs.
- The connection multiplexes:
  - a control stream (Hello, Heartbeat, feature set);
  - **server → executor RPC streams** (`LaunchSession`,
    `PauseSession`, `DispatchProcess`, …) defined under
    `ExecutorControl`;
  - **executor → server streams** for push traffic (recording
    frames, status, log lines);
  - **`AttachSessionTerminal` streams** — long-lived bidirectional
    streams carrying the session-socket follower protocol, which is
    how a client on any machine attaches to a live session's terminal
    (`WS /api/v1/sessions/{id}/terminal`). The server byte-pumps
    between the client's WebSocket and this stream.
  - **`OpenTcp` tunnel streams** for byte-pipe needs (SSH
    pass-through today; reserved for any future port proxy).
- Identity is SPIFFE-issued and rotated by the IdentityProvider
  layer (`crates/ah-identity-provider/`); authorization on each
  RPC uses the `authz_context` block validated by the server.

`/recording/append` and `/recording/finalize` are HTTP-shaped
contracts on the server side, but for enrolled executors the wire
transport is this enrollment channel, not a fresh HTTPS connection.
New work to add executor-resident endpoints (pull side) goes onto
the same channel as new `ExecutorControl` RPC methods (see
[Executor-Enrollment.md §6.3](../Executor-Enrollment.md#63-service-definition-pattern)
for the service shape).

<a id="single-topology-architecture"></a>

##### Single-topology architecture: persistent executor + server

The enrollment protocol has **one** deployment shape. The two
**roles** — server and executor — have clean, non-overlapping
responsibilities and are always present on every host that runs
AH (including a single-developer workstation): a workstation runs
**both** a local server **and** a local executor, and the executor
enrolls with the local server exactly the same way a cloud VM's
executor enrolls with a remote server.

The target end state is one process per role. It is not reached
yet: `ah server start` carries the executor role for the host's
user-scoped enrollments, because nothing brings the executor
process up on a workstation today — see _Where the executor role
actually runs_ below for what that means and what would remove it.

**Responsibilities, fixed**:

- **Server (`ah server start`)**: the REST/SSE/WebSocket API the
  WebUI, TUIs, and Electron apps consume. Hosts the session
  database, the AHR recording sink, the AgentHarborFS branch registry,
  the executor presence tracker. Does NOT mutate user filesystems.
  Issues SVIDs to executors that redeem enrollment tokens.
- **Executor (`ah server enrollment-agent`)**: the persistent
  per-host daemon that drives session execution — spawning agent
  processes, recording PTY / LLM-API frames, materializing
  workspaces, streaming AHR records and pull-RPC responses back
  to whichever server the session belongs to. Multiplexes
  connections to N enrolled servers per
  [Executor-Enrollment.md §2.2](../Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon).

**Where the executor role actually runs.** `ah server start` is also
the per-user daemon that `ah`'s auto-daemonization spawns
(`Auto-Daemonization.md`), and in that capacity it carries the
executor role for the host's **user-scoped** enrollments: it holds
an enrollment pool of the `source = "auto"` rows belonging to the
login sessions in its `HOME`, and each such connection runs the
pull-RPC dispatcher, which spawns agent processes. So `ah server
start` does run agent code, for `auto` rows. The
`ah server enrollment-agent` process carries the same role for the
host's **operator-installed** rows. The split is by provenance and
the row sets are disjoint, so exactly one process dials for a given
`executor_id` — see
[Executor-Enrollment.md §2.2](../Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon).
The reason it is split at all is that nothing brings the
enrollment-agent up on a workstation today, so putting the `auto`
rows in its pool would make automatic enrollment unreachable on
precisely the machines it exists for. What removes the duality is
the last sentence of the next paragraph actually holding — the
auto-daemonization machinery bringing **both** processes up, not
just the server. Until it does, `ah server start` carrying the
executor role for `auto` rows is normative.

**The local-workstation case** is just the degenerate version of
the general topology: two processes on the same machine, talking
to each other over a loopback-bound QUIC port. From the code's
perspective there is no "local mode" — there is only "executor
enrolled with server", with the special case that on a workstation
the server is the auto-spawned local one and the executor is the
auto-spawned local one. The auto-daemonization machinery
(`Auto-Daemonization.md`) brings both processes up the first time
the user runs any `ah` command.

Identity infrastructure for the local case is the
**file-based IdentityProvider**: the local server generates its
own CA keypair the first time it runs, persists it under
`$XDG_CONFIG_HOME/agent-harbor/server-identity.{crt,key}`, and
issues short-lived leaf certs to every VM it enrolls and to the
local executor. The QUIC peer policy on the executor side is
`SanAllowlist` pinned to the local server's CA. No SPIRE server,
no spire-agent — those land only when the operator wires up a
shared-fleet deployment.

**Idle shutdown + on-demand start.** When the local executor has
no sessions running and no pending work for any of its enrolled
servers (no enqueued tasks, no live recording streams, no open
pull-RPC streams), it self-terminates after a configurable idle
window (default 5 min). The platform's service supervisor
(systemd / launchd / Windows Service) is responsible for bringing
it back up on demand. Two activation channels are supported:

1. **Socket activation** (preferred on systemd / launchd): the
   supervisor owns the executor's loopback QUIC port. When the
   server opens a connection to the executor's enrollment address
   to dispatch a new session, the supervisor's socket-activation
   layer materializes the executor process and hands it the
   accepted socket.
2. **Local server triggers**: when the server has work to
   dispatch and the executor is not currently registered as
   `Available` in the presence registry, the server requests its
   service supervisor to start the executor (via `systemctl
start`, `launchctl kickstart`, or the Windows SCM equivalent).

The executor's idle window is per-server: shutdown happens only
when _every_ enrolled server reports no pending work, and the
server-side activation knows to spin it back up when work appears
for any of them. The dormant systemd unit shipped by M12 and the
group-based permission model from M11 are the building blocks; M14
presence transitions ("Lost"/"Reaped") are the trigger for the
server-side activation. Idle shutdown is opt-out via
`ah login service set --idle-shutdown never`.

**Multi-server enrollment** is how a workstation joins a wider
fleet. The same local executor enrolls with additional remote
servers, and for the user's own machine this happens
**automatically**: signing in with `ah login` gives the daemon a
platform session, and the daemon self-enrolls this host with that
server for as long as it runs (see
[Executor-Enrollment.md §2.4](../Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)).
The unattended `ah login --server https://team.example.com --bootstrap-token-file <PATH>`
remains available for hosts nobody is interactively signed in to —
shared build machines, cloud VMs, air-gapped deployments — and for
promoting an automatic enrollment to an operator-managed one.
Either way the user's local UIs can continue to point at the local
server (default) or be directed at a remote one. The
executor's loyalty is per-session: each session is owned by one
enrolled server, and per-enrollment SVID isolation guarantees
that records and pull-RPCs flow to the right one.

**What never changes** regardless of which server a session is
enrolled with:

- The bootstrap-payload shape and the per-VM `ah-bootstrap` →
  `ah-enrollment-daemon` lifecycle.
- The QUIC stream multiplex (control + `ExecutorControl` RPC +
  recording push + pull RPC + `OpenTcp`).
- The `/sessions/{id}/{diff,files,...}` routing — server
  consults the session's executor row, dispatches a pull RPC
  over the enrollment connection.
- The presence state machine (`Available` → `Degraded` → `Lost`
  → `Reaped`) — same thresholds, same reconnect logic.

#### Credential bootstrap for cloud VM images

Cloud VM images (and the local VM images they derive from) are
public artifacts: **the image content MUST NOT contain any
long-lived secrets**. A baked-in SSH host key, server URL, or
enrollment credential leaks to every VM ever spawned from that
image, so any compromise of one image-derived VM compromises every
other instance of the image.

The provisioner therefore injects two credentials at first boot
using the cloud's native per-instance configuration mechanism
(`user-data` / cloud-init for most providers, the equivalent
metadata channel for Tart/Lima/QEMU locally), and both credentials
are scoped to the single VM they were issued for:

1. **Creator-to-VM credential** (administrative back door for the
   provisioner). The daemon — _not_ the human user — generates a
   fresh ephemeral SSH keypair per VM, holds the private half in
   memory or in `$XDG_RUNTIME_DIR` with `0600`, and emits the
   public half into the VM's `user-data` so cloud-init writes it
   to `~admin/.ssh/authorized_keys`. The keypair is discarded when
   the VM is destroyed. This credential exists ONLY for break-glass
   administrative actions (debugging stuck enrollment, force-
   killing the in-VM `ah`, post-mortem capture). It is NOT used
   for routine operation — routine operation is the QUIC RPC
   channel. The VM's local policy MAY further restrict the
   `authorized_keys` entry to a `from=` clause naming the
   provisioner's address.

2. **VM-to-server credential** (the executor's identity for the
   enrollment channel). The server mints a short-lived
   **enrollment token** — a JWT scoped to: server URL, server's
   expected SPIFFE ID, tenant, project, allowed feature set,
   one-time `jti`, narrow expiry (≤ 15 min) — and the daemon
   embeds it in the same `user-data` payload at a well-known path
   (e.g. `/var/lib/ah/enrollment.json`). At first boot,
   `ah server bootstrap-from-carrier` (run by `ah-bootstrap.service`, which reads the carrier and seeds the enrollment registry; the running `ah-enrollment-daemon.service` then performs the JWT redemption)
   posts the token to `POST /api/v1/executors/enroll` on the named
   server. The server validates the JWT, MUST reject any replay
   of the same `jti`, and either returns a fresh X.509 SVID +
   trust bundle directly or registers a SPIRE workload entry that
   the in-VM SPIRE agent then materializes via the Workload API.
   Once the SVID is in hand, the in-VM `ah` opens the QUIC
   connection and the enrollment token is no longer needed. **The
   token does not grant any privilege after redemption.** A server
   that has lost the enrolled VM (e.g. tenant rotation, daemon
   crash with VM still alive) MAY revoke the executor's SPIFFE
   registration; the next SVID rotation then fails and the
   in-VM `ah` shuts down.

Cloud providers with their own instance identity document (AWS
IMDSv2, GCP metadata server, Azure managed identity) MAY substitute
a SPIRE cloud-IID node attestor for the enrollment-token step. The
IID is fetched at boot, presented to the server, and validated
against the cloud's signing keys; the rest of the flow is
unchanged. This is preferred where available because it removes
the token-injection step from the trust path.

Per-session credentials that the agent needs _after_ enrollment
(third-party LLM tokens, the M5 "credential mount manifest", Git
forge tokens) are delivered over the established QUIC channel as
part of the `LaunchSession` payload — they ride the same mTLS-
authenticated, tenant-scoped channel as every other RPC. They are
not baked into the image and not exposed via filesystem mounts
that a co-tenant process on the VM could enumerate.

The same credential-bootstrap protocol applies to local
Tart/Lima/QEMU VMs spawned by an `ah` daemon: the daemon plays the
role of both provisioner and server, mints enrollment tokens for
itself, and injects them via the local hypervisor's user-data
mechanism (Tart `--mount tag=...`, Lima `cloud-init`, QEMU
`-smbios` / `-fw_cfg`). There is no separate "local mode" in the
trust model; only the network distance differs.

> Note (implementation status, 2026-06): Dev-VM-Sessions M4-M6 currently
> ship an interim transport that uses an SSH `-R` reverse tunnel plus a
> Tart `--dir`-mounted "credential manifest" (see
> [Dev-VM-Sessions.md](../Dev-VM-Sessions.md)). That predates this
> single-path decision. It satisfies the developer-workstation case
> functionally but does not meet the security model described here
> (filesystem-mounted credentials, no enrollment token, no SVID
> rotation). Treat it as a legacy path slated for replacement by the
> enrollment-channel flow above; do not extend it to new endpoints.

#### Managed-agent-sandbox attach (the third executor class)

The two preceding sections assume AH (or its daemon) controls the
executor's provisioning step — either via a long-lived SPIRE
enrollment (Class 1, local workstation; Class 2 at the
host-machine level) or via a per-VM first-boot bootstrap (Class 2,
cloud VMs). A third class of executor — **managed agent sandboxes**
such as Codex Cloud / ChatGPT Codex, Antigravity Remote Agents, GitHub Coding
Agent, Claude.ai Code's hosted sandbox, Cursor's hosted agents —
does not give AH that control:

- The third-party provider owns the VM and its lifecycle.
- The provider starts the agent process; AH does not.
- AH cannot inject a bootstrap payload at boot, cannot mint a
  per-VM SVID, cannot run a session-launch RPC.
- What AH _can_ do is rely on the user's task prompt to instruct
  the agent to invoke `ah agent inject-into-parent`, which hot-attaches
  AH's instrumentation to the running agent process and then
  opens the standard enrollment-channel connection.

The identity model is correspondingly different — instead of a
per-VM SVID rotated by SPIRE, the sandbox holds a **long-lived,
per-user attach token** baked into its persistent cached
environment. The QUIC enrollment channel authenticates with the
token instead of with mTLS-and-SVID, but otherwise carries the
same push (recording append) and pull (diff/files/branch) traffic
as Classes 1 and 2.

The full design — Stage-A persistent-environment setup, Stage-B
per-task injection (with the mechanism fallback chain:
`ptrace` → `LD_PRELOAD` → PATH-wrap shim), Stage-C teardown,
MITM-proxy capture of LLM-API traffic, server endpoints
(`POST /api/v1/executors/sandbox-attach`, the user-scoped
attach-token CRUD), per-provider setup-snippet templates, and the
recording-coverage banner the WebUI surfaces so missing-AHR-data
isn't mistaken for inactivity — is normative in
[Managed-Agent-Sandbox-Executor.md](../Managed-Agent-Sandbox-Executor.md).

Recording-coverage caveat in one line: a Class-3 session's AHR
timeline begins when the agent invokes `ah agent inject-into-parent`, not
when the provider's agent process starts. Anything the agent did
before the injection call is unrecorded; the WebUI surfaces this
explicitly so missing data and inactivity are visually distinct.

#### Implementation campaign — the five tracks that retire the interim path

Implementing the single-path design above and retiring the interim
SSH-tunnel transport is sequenced across six tracks. Per-track plan
files (acceptance criteria, owning crates, exact existing tests
to extend and new tests to add per milestone) live alongside the
relevant spec docs:

| Track | Plan file                                                                                                                                                     |
| ----- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| CB    | [Executor-Enrollment.plan.org](../../milestones/Executor-Enrollment.plan.org) M13 — server-side =POST /api/v1/executors/enroll= + bootstrap-pickup            |
| BI    | [Cloud-VM-Bootstrap-Wire.plan.org](../../milestones/Cloud-VM-Bootstrap-Wire.plan.org) — per-platform renderer + in-image services + IMDS guards + Packer gate |
| QC    | [Executor-Enrollment.plan.org](../../milestones/Executor-Enrollment.plan.org) M15 — push + pull RPCs over the enrollment channel                              |
| LS    | (track plan deferred — minor scope; covered ad-hoc inside QC)                                                                                                 |
| LR    | (track plan deferred — purely deletion work after CB+BI+QC+LS)                                                                                                |
| MS    | [Managed-Agent-Sandbox-Executor.plan.org](../../milestones/Managed-Agent-Sandbox-Executor.plan.org) — Class-3, gated on per-provider PoC                      |

Track summaries:

- **CB — Credential Bootstrap (server side).** Mint & redeem
  enrollment-token JWTs; SPIRE workload-registration helper or
  direct cert-issuance path; jti replay-prevention store;
  revocation API; second-stage pickup endpoint
  (`POST /api/v1/executors/bootstrap-pickup/{vm_id}`) per
  [Cloud-VM-Bootstrap-Wire.md §5](../Cloud-VM-Bootstrap-Wire.md#5-payload-too-large-fallback-second-stage-fetch).

- **BI — Base-Image bootstrap-aware.** Per-platform image-recipe
  changes spelled out in
  [Cloud-VM-Base-Images.md §3](../Cloud-VM-Base-Images.md#3-base-image-contents):
  add `spire-agent`, `ah-bootstrap.service`, `ah-enrollment-daemon.service`,
  IMDS firewall rules, macOS `ah-bootstrap` LaunchDaemon; remove
  any baked-in `authorized_keys`, default passwords, or host keys;
  Packer-time guard fails the build if a credential artifact
  survives.

- **QC — QUIC streams for push + pull.** New executor → server
  "Recording" stream class on the enrollment connection feeding
  the same `AhrEventWriterRegistry` as `/recording/append`;
  in-VM recorder backend that writes frames over the stream;
  `ExecutorControl` pull RPCs (`GetSessionDiff`,
  `GetSessionDiffPath`, `ListBranches`, `BranchStatus`,
  `ReadBranchFile`, `WriteBranchFile`, `GetSessionLogs`,
  `StreamSessionEvents`); server REST handlers route to executor
  when the session is executor-resident; `503 +
executor_unreachable` error contract.

- **LS — LaunchSession secrets.** Extend
  `ExecutorControl.LaunchSession` with a `session_secrets` block;
  in-VM session start materializes secrets to per-session tmpfs
  with `0600`; cleanup on session end. Drops the Tart `--dir`
  credential-mount manifest (M5).

- **LR — Legacy Retirement.** **Completed (2026-06-11)** —
  the M4–M6 SSH-`-R` tunnel + `ah-vm-cred-bootstrap` shell
  script + M5 `--dir` cred-mount helpers were deleted from the
  tree as the final deliverable of
  [Legacy-Retirement-Integration.plan.org §LR4](../../milestones/Legacy-Retirement-Integration.plan.org).
  The `--legacy-vm-transport` CLI escape hatch was also
  removed. The live `ah agent start --sandbox vm` flow now
  goes through the LR3 daemon `vm-sessions/launch` endpoint
  and dispatches via `QuicExecuteAgentDispatcher` over the
  M15 QUIC enrollment channel. The retired files are pinned
  out of existence by
  `crates/ah-cli/tests/legacy_files_removed.rs`.

- **MS — Managed-Agent-Sandbox attach** _(currently in `discovery`
  substate)_. The third-executor-class track for Codex Cloud /
  Antigravity / GitHub Coding Agent / Claude.ai Code / Cursor hosted
  sandboxes. Per-user attach-token mint and revocation REST
  endpoints; the `crates/ah-managed-sandbox/` runtime that ships
  the `ah agent inject-into-parent` command (with the `ptrace` →
  `LD_PRELOAD` → PATH-shim fallback chain) and the MITM-proxy that
  captures LLM-API traffic; per-provider setup-snippet templates
  served by the WebUI; WebUI coverage banner so missing data and
  inactivity don't look identical. Detailed milestone breakdown
  MS1–MS6 in
  [Managed-Agent-Sandbox-Executor.md §9](../Managed-Agent-Sandbox-Executor.md#9-implementation-campaign--ms-track).
  **None of the MS milestones ships user-visible feature work
  until at least one provider's end-to-end PoC succeeds** — the
  injection model is currently unvalidated against any real
  managed sandbox; see
  [Managed-Agent-Sandbox-Executor.md §10](../Managed-Agent-Sandbox-Executor.md#10-feasibility-caveat--poc-required-per-provider).
  If every PoC fails the track is withdrawn and Class-3 falls
  back to per-provider integration via the provider's own
  recording API (a much weaker path that this campaign would not
  cover).

Track ordering: **CB and BI run in parallel** (server-side
endpoint and image-side bootstrap are independent), gated by **QC**
(transport on top of established enrollment) and then **LS**
(per-session secrets over QUIC), with **LR** removing the legacy
code last so a regression in any earlier track can fall back to
the interim path during development. **MS** depends on QC (same
transport, different identity provider) and can proceed in
parallel with CB/BI/LS once QC lands.

### Core Concepts

- **Task**: A user-entered prompt/request to perform some coding work.
- **Session**: The running instance of one or more agent-software instances working on a particular task; owns a per‑session workspace and has its own lifecycle and logs.
- **Workspace**: Isolated filesystem mount realized by snapshot provider or copy, optionally inside a devcontainer.
- **Runtime**: The execution environment for the agent (devcontainer/local), plus resource limits.
- **Agent**: The tool performing the coding task (e.g., Claude Code, OpenHands), with configuration for version, count, and settings.

### Lifecycle States

`queued → provisioning → running → pausing → paused → resuming → running → stopping → stopped → completed | failed | cancelled`

A session that ends while its resources are still held reaches `finished` instead of an
outcome, and `reclaimed` when those resources are released without a verdict ever having
been produced: `running → finished → reclaimed | completed | failed | cancelled`. Both are
terminal. See [Agent-Session-Supervision.md § 2.1](../Agent-Session-Supervision.md).

### Security and Tenancy

- **AuthN**: API Keys, OIDC (Auth0/Keycloak), or JWT bearer tokens.
- **Host**: every listener of a single-user server checks the host a
  request names (its `Host` header, or the request target's authority under
  HTTP/2) before anything else: the REST listener, its TLS listener, the
  daemon's token-only session listener and the ACP WebSocket gateway. It
  answers only a host that names it: an IP literal, exactly `localhost` (a
  name under it only when listed: not every browser or resolver keeps those
  off DNS), this machine's host name on a request that came over the
  server's own TLS (over plain HTTP a search domain or an outside resolver
  could give that name to a page), the host of the configured public base
  URL or canonical origin, the hosted front door's
  origin-ingress hosts (`AH_FRONT_DOOR_ORIGIN_HOSTS`), a name in
  `AH_TLS_SANS` (the names the hub's certificate covers), or a name listed
  in `AH_DAEMON_ALLOWED_HOSTS` (comma-separated). Any other host is answered
  `421 Misdirected Request`, whatever the route and whatever credential the
  request carries. A page a browser loaded from a name that resolves to
  this machine (DNS rebinding) names its own host, so it is refused, as the
  browser-handoff view proxy refuses it
  ([Browser-Command.md](../Browser-Automation/Browser-Command.md) § "Handing
  the page to a person"). A request that names no host at all is not a
  browser's and is not refused for it; a `Host` header that is present but
  empty names an empty host and is refused. The refusal names
  `AH_DAEMON_ALLOWED_HOSTS`, the setting that lets a deployment answer
  another name. A hub configured with a public domain answers it: the hub
  module and the launcher's runtime selection put the domain in
  `AH_DAEMON_ALLOWED_HOSTS`. A multi-tenant deployment authenticates every
  request and its front door owns its host policy, so it does not apply
  this check. The metrics listener (`--metrics-listen`), which serves
  read-only counters to a collector, does not check the host.
- **Origin**: every listener of the REST server (its REST and TLS
  listeners, the daemon's session listener and the ACP gateway) in every
  deployment (a WebUI cookie is an ambient credential in each) refuses,
  with `403 Forbidden`, a request a
  browser page of another origin sent that changes state (any method but
  `GET`, `HEAD` and `OPTIONS`), upgrades to a WebSocket, asks for an event
  stream, or is a `GET` with a side effect (a delivery operation marked
  retrieved, the requirements ledger recomputed, a chat integration's install flow
  started). "Another origin" is any `Origin` but the request host's own
  (over `http` or `https`, whatever scheme the listener itself serves, so
  that a daemon behind a TLS-terminating proxy without a configured public
  URL keeps its WebUI), the configured public base URL's and canonical
  origin and those listed in `AH_DAEMON_ALLOWED_ORIGINS` (comma-separated);
  `Origin: null`, which a sandboxed frame or a `file:`
  or `data:` page sends, is always another origin. A request without
  `Origin` whose `Sec-Fetch-Site` is `cross-site` or `same-site` (a
  top-level navigation from another site sends no `Origin`) counts as one
  too. A request with neither header is not a browser's (the CLI, the TUI,
  an SDK, a server) and is not refused for it. Exempt are the routes that
  authenticate a cross-site browser caller themselves: the browser-handoff
  view's WebSocket (its sandboxed page sends `Origin: null` with a ticket)
  and the SAML assertion consumer. CORS answers a preflight only from the
  origins this check accepts; a server started with `--cors` (a development
  and test switch, which the WebUI development server needs) also accepts
  any loopback origin, never any origin, and a server without it accepts no
  other loopback origin. As a
  second wall, every route that parses a raw body as JSON (task creation
  first) refuses a state-changing request whose body's media type is not
  `application/json` or `application/*+json` with
  `415 Unsupported Media Type`, whatever its origin and whether or not the
  request declares its body's length, so no cross-site form or
  `text/plain` POST reaches them. A
  side-effecting `GET`'s query is read decoded, as its route reads it. The
  checks are the shared `ah-http-guard` crate's, applied by those
  listeners.
- **Listener**: every REST listener refuses at start, before it binds, to serve without a credential on an address other than loopback (`127.0.0.0/8` or `::1`): the REST listener of `ah server start` and that of the standalone `ah-rest-server` binary (`--bind`, or `bind_addr` in its `--config` file). The rule looks at the address the listener is asked for and, once it is bound, at the address it really has. The mock server (`mock_server --bind`) serves loopback only, with `--named-api-keys-file` too, because its test controls ask for no key. An in-place upgrade of `ah server start` keeps the listener its predecessor opened under this rule. The unspecified addresses (`0.0.0.0`, `::`) listen on every interface and an IPv4-mapped address (`::ffff:127.0.0.1`) is an IPv6 one, so neither is loopback. A credential is, for `ah server start`, an API key, named API keys, a hub bootstrap state or a JWT secret, and for the standalone binary `AH_API_KEY`, `AH_JWT_SECRET` or an `[auth.api_keys]` table in its `--config` file (an empty table counts too: it admits no key; an entry whose key is empty, or only white space, is refused when the file is loaded, because an empty key is no credential). An `AH_API_KEY` or `AH_JWT_SECRET` that is empty, or only white space, is no credential and is read as unset, because anyone can sign a token with such a JWT secret. A multi-tenant server needs none of them for REST: it resolves every request to the caller's own organization or refuses it, never to the tenant-zero owner. A server with the platform's identity fixtures (`[platform] enabled` and `local_identity_fixtures_enabled`) serves loopback only, whatever credential it has, because anyone can sign up on it. The standalone server's ACP gateway listeners, its WebSocket (`[acp] bind_addr`, when `[acp] enabled`) and its socket, need a login on loopback too: the server refuses to start with one unless one of the standalone binary's credentials is set and the ACP auth policy is not anonymous. Their connections do not go through the REST tenant middleware, so a multi-tenant deployment is no login there. Every REST listener applies one rule (`ah_rest_server::auth::bind_policy`), so they cannot differ; what counts as a credential for the standalone binary's listeners is in `ah_rest_server::auth::listener_auth`, and `ah server start` resolves its own. The metrics listener of `ah server start` (`--metrics-listen`) serves no API, carries no credential and is placed by the operator ([CLI/server.md](../CLI/server.md), "OPTIONS (metrics)").
- **AuthZ (RBAC)**: Roles `admin`, `operator`, `viewer`; resources scoped by `tenantId` and optional `projectId`.
- **Network policy**: Egress restrictions and allowlists per session.
- **Secrets**: Per‑tenant secret stores mounted as env vars/files, never logged.
- **Roles that only read**: The organization roles `viewer` and `billing_admin` only read: every method but `GET` and `HEAD`, every WebSocket and every `GET` route that changes something answers them `403 Forbidden`, except for the person's own preferences, notifications and push subscriptions and, for `billing_admin`, the billing ([Organizations and Teams § Roles that only read](../Organizations-and-Teams.md#roles-that-only-read)).

### API Conventions

- **Base URL**: `/api/v1`
- **Content type**: `application/json; charset=utf-8`
- **Idempotency**: Supported via `Idempotency-Key` header on POSTs.
- **Pagination**: `page`, `perPage` query params; responses include `nextPage` and `total`. `GET /api/v1/sessions` pages by keyset: its `nextPage` names `after=<cursor>` ([List Sessions](#list-sessions)). It also takes `offset`, where the page starts in the list (from 0, in place of `page`), and then echoes it as the response's `offset`; its `nextPage` still names `after=<cursor>` (`[status:approved]`, [List Sessions](#list-sessions)), so a reader that follows `nextPage` reads the sessions before its first page once, never again on each later page.
- **Filtering**: Standard filters via query params (e.g., `status`, `agent`, `projectId`).
- **Errors**: Problem+JSON style:

```json
{
  "type": "https://docs.example.com/errors/validation",
  "title": "Invalid request",
  "status": 400,
  "detail": "repo.url must be provided when repo.mode=git",
  "errors": { "repo.url": ["is required"] }
}
```

#### Reserved paths and the WebUI fallback

_Decision Q105 (2026-10-29)._ A server that serves the WebUI (`ah webui`,
`ah server start`, the fleet hub) serves it from the same listener as the
API, as a fallback after every route: a path that is a WebUI file is that
file, and any other path is the SPA's `index.html`, so client-side routes
load. Two prefixes are **reserved** and never get the SPA:

- `/api` and everything under `/api/`;
- `/.well-known` and everything under `/.well-known/` (the well-known URIs
  of [RFC 8615](https://www.rfc-editor.org/rfc/rfc8615)).

A request under a reserved prefix that no route and no WebUI file answers is
a `404` with a Problem+JSON body (`application/problem+json`, `instance` the
path), with or without WebUI assets. A file the WebUI build itself ships
under `.well-known/` is still served. A prefix matches whole path segments
only: `/apiary` is a client-side route.

The directories the WebUI build writes its own files to (`/assets/`,
`/_build/`, and `/legacy/` for the display-only page's legacy bundle,
WebUI-PRD.md WCALL-REQ9, "Older TV browsers") are not client-side routes
either: a path under one that names no file is a `404`, and so is a missing
service worker or web app manifest. A browser loading a script or stylesheet
from there would otherwise get the SPA's page and fail on it as a file that
does not parse. ☐ The `/legacy/` part is not built yet. _Approved 2026-12-27 by the principles council (q-20261219T064333-ad2f83)._

_Rationale._ Machine clients request these paths. A `200 text/html` page in
place of a missing document reads to them as a document that exists and
does not parse: the fleet hub answered
`/.well-known/agent-harbor/proxy-ca.json`, which only the remote LLM proxy
serves (on its own listener), with the WebUI's page. The server serves no
`/.well-known/agent-harbor/*` path today; the client-side consequence is
[Remote-LLM-Proxy-Trust.md § The server's CA report is unavailable](../Remote-LLM-Proxy-Trust.md#the-servers-ca-report-is-unavailable).

### Data Model (high‑level)

- **Session**
  - `id` (string, ULID/UUID)
  - `tenantId`, `projectId` (optional)
  - `task`: prompt, attachments, labels
  - `agents`: array of agent configurations (type, version, count, settings)
  - `runtime`: type, devcontainer config reference, resource limits
  - `workspace`: snapshot provider, mount path, host, devcontainer details
  - `vcs`: repo info and delivery policy (PR/branch/patch)
  - `status`, `startedAt`, `endedAt`
  - `links`: SSE stream, logs, IDE/TUI launch helpers

### Endpoints

#### Health and Version

- `GET /api/v1/healthz` → liveness probe. Returns `200 OK` when the HTTP server is running.
- `GET /api/v1/readyz` → readiness probe. Returns `200 OK` only when required server dependencies are initialized.
- `GET /api/v1/version` → build/version metadata for clients and diagnostics. It needs no authentication and no tenant, in every deployment mode, so a client can ask any hub it knows the address of. The answer is `200` with `{"version": "<string>", "build_info": {"pkg_version", "git_sha", "git_branch", "git_dirty", "git_describe", "build_profile", "build_timestamp", "is_release"}}`: `version` is the server build's version as `ah --version` prints it, without the parenthesised build details (`0.6.17`, or `0.6.17-dev+a1b2c3d.main` for a development build), `pkg_version` the Cargo package version, and the `git_*` fields `null` (`git_dirty` `false`) when the build embeds no Git metadata. The session viewer's version popup shows `version` ([Session-Viewer-Status-Bar.md § Version popup](../Session-Viewer-Status-Bar.md#version-popup)).
- `GET /api/v1/openapi.json` → generated OpenAPI schema for the REST service. `/openapi.json` remains available as a compatibility alias for tools that expect the schema at the server root.

  _Proposed amendment 2026-11-30 (Note 727; gap (c) of a client's
  session-driving gap analysis): the published contract describes routes,
  not only types._ Until now the published contract,
  `public-repo/api/openapi.json`, carried 934 schemas and `"paths": {}`. A
  client generated from it, or one checking which routes exist, found none.
  From now on:
  - The contract crate's document (`ah_rest_api_contract::openapi_schema()`,
    which the published file is dumped from) declares the routes a client
    drives a session with, each with its method, parameters, request and
    response types and status codes:
    - `POST /api/v1/tasks`
    - `GET /api/v1/sessions`, `GET /api/v1/sessions/{id}`
    - `GET /api/v1/sessions/{id}/events` (SSE) and
      `GET /api/v1/sessions/{id}/events/history`
    - `POST /api/v1/sessions/{id}/prompt`
    - `POST /api/v1/sessions/{id}/feedback/{request}/respond`
    - `POST /api/v1/sessions/{id}/stop`
    - `GET /api/v1/session-lifecycle/events` (SSE)
    - `GET /api/v1/inbox`

    The input, permission-answer and interrupt routes join the list once
    their contract types exist (gaps (b) and (a)).

  - The routes are described in the contract crate, beside their types, so
    the published file stays the Apache-2.0 contract and is generated
    without building the server. `GET /api/v1/openapi.json` serves the
    server's own document with the contract's routes merged in.
  - Every `$ref` in the published document names a schema it defines.
  - A test of the server checks that each path and method the contract
    publishes is mounted, so the document never promises a route the
    server does not serve. A route added to the contract without a handler
    fails that test.

- `GET /docs/` → Swagger UI for the generated schema.

#### Platform Capabilities

- `GET /api/v1/platform/capabilities`

Returns the deployment's runtime configuration so clients can show or hide features at startup. Always returns `200 OK`.

Response:

```json
{
  "mode": "local",
  "auth": false,
  "billing": false,
  "teams": false,
  "managedExecutors": false,
  "pdfExport": false
}
```

Field semantics:

- `mode`: one of `"local"` (single user, no platform features), `"self_hosted"` (single-user platform features enabled, e.g., billing dashboards for the operator), or `"hosted"` (multi-tenant platform with full teams/billing).
- `auth`: `true` if the server enforces authentication.
- `billing`: `true` if billing-related endpoints (`/api/v1/billing/*`, customer portal, etc.) are wired and a billing portal URL is configured.
- `teams`: `true` if multi-tenant org/team management is enabled.
- `managedExecutors`: `true` if the server offers managed remote executors that clients can provision.
- `pdfExport`: `true` if server-side PDF conversation export is configured.

WebUI clients call this on startup to gate platform-only UI (executor provisioning, org settings, billing pages) so a local-mode server doesn't show dead controls.

#### Create Task / Session

_Proposed amendment 2026-12-01 (Notes 743, 747; finding (1)): a task that
names no `sandbox` (and no top-level `sudo`) runs unrestricted. Its agent
starts no `ah-sandbox-*.scope` unit, so it needs no user systemd bus, which
an isolated test server cannot reach. The default AgentHarborFS working copy
needs a FUSE mount. A test server that has none uses
`"working_copy_mode": "in_place"` or `"git_worktree"`._

- `POST /api/v1/tasks`

> **Durability, idempotency, and active-active semantics.** When a task/
> session causes the server to provision execution substrate (a cloud VM,
> devcontainer, pod, or Nomad alloc), the server records a durable
> **instance lease** (`state=creating`) and **commits it before** invoking
> the substrate — so a crash or hot upgrade mid-launch never orphans a
> billing resource. See
> [Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md).
> Two contract implications:
>
> - **Idempotency key.** Clients SHOULD send an `Idempotency-Key` header
>   on `POST /api/v1/tasks` (and other instance-creating mutations). The
>   server maps it to the lease so a retried request after a network blip
>   or a replica failover returns the original task/lease rather than
>   provisioning a second instance.
> - **Team-sharded routing.** The server fleet is active-active but
>   ownership is **sharded by team**: each team is owned by one replica at
>   a time (see the HA spec §4). Cross-team reads (e.g. "list my teams")
>   are served by any replica off the shared backend; **team-scoped
>   mutations and live session control route to that team's owning
>   replica** (load-balancer hash on the team/workspace, or a transparent
>   proxy/redirect). This is invisible to clients beyond the usual
>   redirect-following. A session's terminal state is only reported after
>   its instance lease is confirmed terminal (resource actually gone).

Request (current `CreateTaskRequest` contract):

```json
{
  "tenantId": "acme",
  "projectId": "storefront",
  "prompt": "Fix flaky checkout tests and show failing output.",
  "repo": {
    "mode": "git",
    "url": "https://github.com/acme/storefront.git",
    "branch": "feature/agent-task",
    "commit": null
  },
  "runtime": {
    "type": "devcontainer",
    "devcontainerPath": ".devcontainer/devcontainer.json",
    "resources": { "cpu": 4, "memoryMiB": 8192 }
  },
  "workspace": {
    "snapshotPreference": ["zfs", "btrfs", "overlay", "copy"]
  },
  "agents": [
    {
      "type": "claude",
      "version": "latest",
      "count": 1,
      "settings": {
        "model": "sonnet",
        "maxTokens": 8000
      }
    }
  ],
  "sandbox": {
    "mode": "static",
    "allow-network": true,
    "containers": true,
    "blacklist-paths": ["/home/user/.ssh", "/home/user/.gnupg"],
    "limits": {
      "pids-max": 2048,
      "memory-max": "4G"
    }
  },
  "output": {
    "format": "text",
    "flavor": "native",
    "nonInteractive": false
  },
  "delivery": {
    "mode": "pr",
    "targetBranch": "main"
  },
  "fleet": {
    "mode": "multiOs",
    "shape": {
      "linux": { "min": 1, "max": 2 },
      "macos": { "min": 1, "max": 1 },
      "windows": { "min": 0, "max": 1 }
    },
    "requiredHosts": ["linux-build-01"],
    "optionalHosts": ["windows-11-01"],
    "leader": {
      "os": "linux",
      "host": "linux-build-01"
    }
  },
  "requires": [{ "feature": "gpu.cuda", "versionReq": ">=12.0" }],
  "labels": { "priority": "p2" },
  "origin": { "channel": "launcher" },
  "webhooks": []
}
```

**Declaring where the task came from** is the `origin` field: the channel the task arrived on, as a `ChannelOrigin` (`channel`, plus `conversationId` / `threadId` for a chat channel). The server records it on the task, and every feedback request the task raises is delivered back on that channel ([Communication-Channels.md §Channel Symmetry](../Communication-Channels.md#channel-symmetry)). Agent Harbor's own surfaces declare themselves (`launcher`, `tray`, `webui`, `cli`); a request that omits the field arrived on the REST API channel and is recorded as `rest_api`. A malformed origin (an empty or non-identifier `channel`, a blank reference, an unknown key) is `400`.

**Declaring what the work needs** is done through the top-level `requires` array, which is separate from `fleet`. `fleet` picks how many hosts of which OS and which hosts by name; `requires` constrains what any host running this task must be able to **do**, in the capability vocabulary executors already advertise ([Executor-Enrollment.md §Capability advertisement](../Executor-Enrollment.md)). Without it a caller could say "give me a macOS host" or "give me host X" but not "this task needs a CUDA executor".

It is deliberately not a key inside `fleet`, because setting `fleet` selects multi-host fleet execution and runs host assignment — a task that merely needs a GPU must not become a fleet task by saying so. The two compose.

Entries accept a short form (`{ "feature": "os.windows" }`, with an optional `attributes` map for equality constraints) or the explicit `RequiredFeature` shape (`name`, `versionReq`, `attributeConstraints`, `scopeRequired`). Both deserialize into the one type the placement matcher takes.

`requires` here is the **outer bound** of the task's envelope. A sub-session (`POST /tasks/{id}/sub-sessions`) or a task-graph node may declare its own `requires`, and the two lists are matched together as a conjunction — which can only ever narrow the reachable set, never extend it. Work whose requirements no member of the task's fleet satisfies is refused with `409 { "error": "no_matching_executor", "unmet": [{ "name": "os.windows", "reason": "..." }] }`, naming the feature that was missing rather than landing somewhere wrong.

**A server for several people runs no session on its own executor unless its administrator allows it.** A server serves several people when it is a multi-tenant deployment, or a single-user one whose `[auth.api_keys]` table gives keys to people by name; the per-user daemon has no such table, since its keys and its session secret all belong to its owner. Such a server, when its own executor runs sessions (without the platform, or with the hosted shape's local identity fixtures), starts none of them, created, scheduled, forked or resumed, and none of the orchestrated engines (`agent-harbor`, `manager-harness`), unless `run_tasks_of_other_people = true` stands in the `[execution]` section of the server's own configuration file; no variable, user's file, repository, workspace or task sets it. With it set, whoever may start tasks on the server shares the account the server runs as. Without it, the refusal names the setting and says what it means. Task creation refuses an orchestrated task with it. The executor refuses a session when it would start it: a created, scheduled or forked session fails, and its events carry the refusal before the status that ends it; a resume fails with the refusal. A server with one person and no `[auth.api_keys]` table isn't affected; since the server can't tell whether the names in that table are different people, one that lists only its owner's own key there needs the setting too.

**Hosted deployments run every session on the organization's own executors.** In a multi-tenant platform deployment with the BYO executor gateway enabled (`platform.byo_executor_enabled`), the server never runs a tenant's session itself. Every path that creates one places it on a live executor of the caller's organization, and the server's own executor claims nothing. The contract for each path is in [Hosted-Tenant-Isolation.md §Hosted session placement](../Hosted-Tenant-Isolation.md#hosted-session-placement). For this endpoint:

- The candidates are the organization's live executors that serve the active team, and the task's `requires` binds the task's own sessions too. `labels["agentHarbor.executorId"]` pins one executor.
- No executor connected (or the pinned one not live) is `503`. Requirements no connected executor satisfies is `409 no_matching_executor`. Both are returned before any task row exists.
- When the only executors that could take the work are managed executors the managed-host rule refuses ([Executor-Enrollment.md §3.1.1](../Executor-Enrollment.md#311-identity-domains), "Managed executors"), the answer is `409 {"error": "managed_windows_host_not_single_principal"}` (an unbound Windows managed host) or `409 {"error": "managed_host_sessions_not_isolated"}` (a multi-principal managed host whose sessions run on the host and can become root), with a `detail`. A customer's own executors are never refused this way.
- `llmProvider` is refused: the agent's credentials stay on the executor host.
- `workspace_path` is a path on the executor. The server does not validate it against its own allowed prefixes.
- The session row, its launch parameters and its executor assignment commit in one transaction. The session's executor result ends the session, and the task is final once all of its sessions are.

A hosted deployment without the executor gateway refuses session creation with `503`.

Each entry of `agents` may also carry a `tier` name. That mapping is what a sub-session's `tier` field resolves against: the caller names `heavy`, the server resolves it, and no response says which agent or model backed it. A task that declares no tiers resolves every tier to its own agent; a task that declares some **refuses** a tier it does not declare rather than falling back to its most capable agent. See [Task-Orchestration-SDK.md §Requirements, not resources](../Task-Orchestration-SDK.md).

**Pinning a task to a specific executor** is done through the `fleet` block by declaring a single-host fleet:

```json
"fleet": {
  "mode": "single",
  "requiredHosts": ["executor-a"]
}
```

Earlier drafts of this request accepted a parallel `workspace.executionHostId` field for the same purpose; that field has been removed in favor of the unified `fleet.requiredHosts` mechanism so there is exactly one way to express host preference. Callers updating from the legacy field should move the value into `fleet.requiredHosts`. Servers accept the legacy field for one release for backward compatibility but ignore it.

**Workspace vs Repository.** Agent Harbor distinguishes between a **workspace** and a **repository**:

- A **repository** is a single VCS root (a Git repo, identified by `url` + `branch` + optional `commit`). The `repo` field on this request describes the repository the agent will operate on.
- A **workspace** is the broadest local scope — a directory that contains one or more repository roots as children. Workspaces own the resources tasks consume: the Agent Memory, the Manager Agent instance, and the set of running tasks themselves. See [Workspaces.md](../Workspaces.md) for the full definition, the workspace auto-detection algorithm, and server registration semantics.
- Single-repository workspaces (the common case) are implicit: the repo root is its own workspace. The `repo` field in this request body is sufficient. Multi-repository workspaces are auto-detected on the executor side per [Workspaces.md §Auto-Detection Algorithm](../Workspaces.md#auto-detection-algorithm); future revisions of this request will allow callers to declare the workspace explicitly when they want to override detection.
- Within a workspace, the **semantic index** is maintained per-repository (a workspace-level search fans out across constituent repo indexes). Memory files and Manager Agent state are workspace-scoped.

The `workspace` field on this request configures workspace-level _execution preferences_ such as snapshot backend selection. Its optional `id` names the enrolled workspace the task runs for by its catalog identity (`ws_<ULID>`); it must be a workspace of the caller's team (`404` otherwise). The task and its sessions record it, and each session's configuration resolution then merges that workspace's DB workspace layer (see [Workspaces](#workspaces)). Without `id` the task names no workspace identity, and its sessions resolve the organization and team layers only. Executor host pinning is configured through `fleet.requiredHosts`.

Notes:

- `prompt` is a required non-empty text string in the current REST contract. Use `contextFiles` or `taskContextFiles` for additional workspace context; multi-modal ACP content blocks are not accepted by REST task creation.

- ✓ **Admission** ([Execution Profiles](../Execution-Profiles.md#admission), WA5). `executionProfile` (optional `{ profile?, revision?, overrides? }`) names the execution profile the task runs under — its configuration layers in the caller's organization, team and (when `workspace.id` names one) workspace scope, or a published revision of the caller's team — and the launch's explicit overrides of it. The request's inline fields resolve together with it; a field set both inline and by the profile without an override is refused as `ambiguous-field`, and an empty `agents` list leaves the agent to the profile. The resolved contract is authorized against what holds now (the workspace, the pinned sandbox profile, untrusted layers, the dependency closure against the repository grant, credential release) and persisted before the task row exists; everything the server does next works on the request rebuilt from it. A refusal is `422` `{ "error": "admission_refused", "detail", "diagnostics": [FieldDiagnostic] }`. `Idempotency-Key` makes a retry run under the contract it was admitted with: `200` with the original task, or the task created under the persisted contract when the original stopped before its task existed; changed configuration defaults do not apply, and the same key with a different request is `409`. `GET /api/v1/tasks/{id}/execution-contract` returns the task's `ExecutionContractRecord`.
- ✓ **Launch from a named starting point** ([Named Starting Points](../Named-Starting-Points.md#eligibility-at-admission-nsp5), NSP5). `executionProfile.namedStartingPoint` (`{ name, contraction?: "accept" | "decline", inheritsFromSession?, configuredAccounts?: [{ agent, name, provider? }] }`) starts the task's session from the current publication of the starting point `name` of the task's workspace. Admission offers the largest selection of its closure the agent is admissible on (by the accounts the server holds for the agent in its credential registry, narrowed by `configuredAccounts` when sent, and the repositories' `[repo.llm-policy]`; NSP-REQ12) and records it in the contract's `contraction` (`removedRepositories`, `removalReasons`, `reason`); `422` diagnostics on `executionProfile.namedStartingPoint`: `unknown-starting-point`, `contraction-cuts-dependency` (naming each `repository → dependency` edge), `contraction-declined` (the offered record in the message), `named-starting-point-leaves-repositories-out` (the session would leave repositories of the starting point out; such a session is not started in this release. The message names each repository with its reason. Use an account every repository of the starting point admits, or a starting point that holds only the repositories the session may use. Also the answer to a branch, a continuation on an executor, a `switch-os` and a task `fromSnapshot` of a session that leaves repositories out), `session-accounts-undetermined` (the server cannot determine the accounts of the session's agent: the request carries `llmProvider`, names no single known agent, or the server holds no credential registry or no active account of the agent; never admitted on the full selection), `reported-accounts-not-held` (`configuredAccounts` names none of the server's accounts of the agent; labels only narrow), `named-starting-point-conflicts-with-starting-point` (the request also selects another starting point with `fromSnapshot` or the profile's `starting-point`; a `repo.url` is accepted, and the executor selects no starting point on top of the view), `session-history-undetermined` (a session of the inherited lineage is absent, has no admitted contract, or records no policy, contraction or closure to read its exposure from; never read as an empty history), and RAR3's `disjoint-repository-llm-policy` on `repositories` for an inherited transcript that has seen a removed repository — the history of the session the task's `parentSessionId` names (recorded as the session it forks from), and transitively of every session the server records it as spawned by, forked from or continuing, is inherited whether or not `inheritsFromSession` names it. The session's contraction is read with `GET /api/v1/sessions/{id}/execution-contract` (`contract.contraction`).

- `extensions` is an optional `ExtensionsRequest` (serde default — omitting it falls through to the layered/database defaults, exactly as `manager.auto_answer` is carried on `CreateTaskRequest`). It carries the per-task [Extensions](../Extensions.md) selection:

  ```json
  "extensions": {
    "with": [
      { "name": "figma-wireframing" },
      { "name": "repo-stats", "version": "1.0.0", "options": { "window": "90d" } }
    ],
    "without": ["legacy-linter"],
    "roles": {
      "reviewer": {
        "with": [{ "name": "spec-review" }],
        "without": []
      }
    }
  }
  ```

  - The field was `extras` before the Extensions rebrand. A request that still sends a top-level `extras` is refused with `400`, naming `extensions`, rather than having the key dropped silently, and a scheduled task or an Extension's schedule template whose task payload still carries it is refused the same way when it fires or is materialized. Stored requests (a session's request for its relaunches, a scheduled task's payload) were rewritten to the new key by the `20261128000300_task_request_extensions_key` migration, on SQLite and PostgreSQL.
  - Each `with` entry is a structured `{ name, version?, options? }` (not a bare name), so a per-task option map layers over the resolved scope options for that one task. `without` entries are bare names and always win over a simultaneous `with`.
  - `roles.<role>` carries a per-role `{ with, without }` selection for a session-loop sub-agent (`planning` / `implementation` / `reviewer` / …) or a review role; each role's effective set is `UNION(task session-affecting set, role set)` minus the role's `without`. Only `affects_sessions = true` Extensions are eligible per-role.
  - The server resolves the effective set from the merged `extensions.*.enabled` keys (the union of the tenant / team / workspace / repo enabled Extensions by construction, with fragment `enforced` pins applied during the merge) → these overrides → the paid-SKU entitlement gate + disabled-state clamp. An Extension whose merged `extensions.<name>.disabled` key is `true` is excluded and surfaced with its remediation (`extensions.<name>.remediation-file` markdown when set, else the inline `extensions.<name>.remediation` string) rather than injected.

- `output` is a required field that configures agent output behavior. See [Output-Modes.md](../Output-Modes.md) for the full definition of each option; this request accepts the following JSON fields:
  - `format`: one of `"text"`, `"basic-text"`, `"json"`, `"stream-json"` (default: `"text"`).
  - `flavor`: one of `"native"`, `"ah"` (default: `"native"`).
  - `nonInteractive`: boolean (default: `false`).
  - `strict`: boolean (optional, default: `false`). When `true`, the server returns `400 Bad Request` if the requested combination cannot be honored natively by the selected agent (rather than silently falling back to the closest supported combination).

- `agents` (required): Array of agent configurations for task execution. REST clients should use the client JSON shape:
  - `type`: Agent software type - `"claude"`, `"codex"`, `"copilot"`, `"gemini"`, `"opencode"`, `"qwen"`, `"cursor-cli"`, `"goose"`, `"amp"`, `"acp"`, or cloud variants (`"cloud-codex"`, `"cloud-copilot"`, `"cloud-cursor"`)
  - `version`: Version string (e.g., `"latest"`, `"1.0.0"`)
  - `settings.model`: Model identifier string (e.g., `"sonnet"`, `"gpt-5"`, `"claude-3.5-sonnet"`)
  - `count`: Number of instances to spawn (default: 1)
  - `settings`: Agent-specific key-value settings; `model` is promoted to the typed model field internally
  - `displayName` (optional): Display name for UI purposes
  - `acpStdioLaunchCommand` (optional): Custom ACP agent command for `acp` agent type. This allows spawning custom ACP-compatible agents via stdio.
    - `binary`: Path to the executable (e.g., `"mock-agent"`)
    - `args`: Array of arguments (e.g., `["--scenario", "/path/to/scenario.yaml"]`)
    - Alternative: String form accepted (e.g., `"mock-agent --scenario /path/to/scenario.yaml"`)
  - Generated Rust/OpenAPI clients may also use the native shape `{ "agent": { "software": "Acp", "version": "latest" }, "model": "mock-agent", ... }`, where `software` uses the generated enum names.

  **Example with custom ACP agent:**

  ```json
  "agents": [
    {
      "type": "acp",
      "version": "latest",
      "count": 1,
      "settings": {
        "model": "mock-agent"
      },
      "acpStdioLaunchCommand": {
        "binary": "mock-agent",
        "args": ["--scenario", "/path/to/scenario.yaml"]
      }
    }
  ]
  ```

  This is equivalent to the CLI flag `--acp-agent-cmd "mock-agent --scenario /path/to/scenario.yaml"`.

- `llmProvider` (optional): Configures the LLM backend for agent execution. When specified, the REST server may automatically enable the LLM API Proxy for API style translation or statistics gathering:

  ```json
  "llmProvider": {
    "apiStyle": "openai",
    "baseUrl": "https://api.openai.com/v1",
    "apiKey": "sk-...",
    "model": "gpt-4"
  }
  ```

  - `apiStyle`: Provider's API format (`"openai"` or `"anthropic"`). Used to determine if translation is needed.
  - `baseUrl`: Base URL for the LLM provider API (e.g., `"https://api.openai.com/v1"` for OpenAI, `"https://api.anthropic.com"` for Anthropic)
  - `apiKey`: API key for authentication with the provider
  - `model` (optional): Model identifier to use (e.g., `"gpt-4"`, `"claude-3-opus-20240229"`)

  **Automatic Proxy Enablement:** When `llmProvider` is configured and the provider's `apiStyle` differs from the agent's native style, the LLM API Proxy is automatically enabled for format translation:
  - OpenCode, Codex, Goose: Native OpenAI format → proxy enabled if `apiStyle: "anthropic"`
  - Claude Code: Native Anthropic format → proxy enabled if `apiStyle: "openai"`

  **Agent Environment Configuration:** When `llmProvider` is specified, the server automatically configures each agent type with the appropriate environment variables:

  | Agent           | Environment Variables                                            |
  | --------------- | ---------------------------------------------------------------- |
  | **OpenCode**    | `OPENAI_BASE_URL` (with `/v1` suffix), `OPENAI_API_KEY`          |
  | **Codex**       | `OPENAI_BASE_URL` (with `/v1` suffix), `CODEX_API_KEY`           |
  | **Claude Code** | `ANTHROPIC_BASE_URL` (without `/v1` suffix), `ANTHROPIC_API_KEY` |
  | **Goose**       | `OPENAI_HOST` (without `/v1` suffix), `OPENAI_API_KEY`           |

  The server normalizes the `baseUrl` appropriately for each agent:
  - For OpenAI-native agents (OpenCode, Codex): Ensures URL ends with `/v1`
  - For Anthropic-native agents (Claude Code): Uses URL without version suffix
  - For Goose: Uses host-only URL format as required by Goose's configuration

- `statistics` (optional): Configures token counting and request logging. When enabled, requires the LLM API Proxy:

  ```json
  "statistics": {
    "gatherTokenStats": true,
    "logLlmRequests": false
  }
  ```

  - `gatherTokenStats`: Enable token counting and cost estimation. Results are included in task completion events.
  - `logLlmRequests`: Enable full request/response logging for debugging. Generates large log volumes.

  **Note:** Both statistics features require the LLM API Proxy to intercept traffic, so enabling either will automatically spawn the proxy even if no API style translation is needed.

- `sandbox` (optional): Configures the security sandbox environment for agent execution. See [Local-Sandboxing-on-Linux](../Sandboxing/Local-Sandboxing-on-Linux.md) for full details.
  - Omitted, the task's agents run under the launcher's default sandbox profile, `local`, resolved on the executor as `ah agent start` and the direct launchers resolve it ([CLI/sandbox.md § Sandbox Profile Selection and Shared Flags](../CLI/sandbox.md#sandbox-profile-selection-and-shared-flags)). Before 2026-12-01 an omitted `sandbox` ran them unsandboxed.
  - `profile`: `"disabled"` runs the task's agents without a sandbox (the launcher gets `--no-sandbox` and none of the sandbox flags the other keys become); a task whose agents need the host says so here. ☐ Proposed (pending the operator's review): `"local"` runs them in the `local` profile, whatever the configuration or `AH_SANDBOX_PROFILE` on the server selects (the launcher gets `--sandbox-profile local`; an agent launched over ACP is given no profile). The server supports `"local"` and `"disabled"`; a task that names no profile runs in the one that the server's own configuration selects, `local` unless that was changed. Work that names another profile is refused before anything is started, with an answer that names the profile: `400` from `POST /api/v1/tasks` (also when the task's execution profile names it), `POST /api/v1/sessions`, a sub-session, a branch and a resume; a schedule's run is rejected, and the launch or operation of a session stored with such a profile fails, with the same words. The TUI and the local daemon refuse it before they send the task. A `sandbox` that names `"disabled"` together with any other key (`mode`, `allow-network`, `rw-paths`, `limits`, `sudo`, …), or beside a top-level `sudo` (which the server would fold into `sandbox.sudo`), is refused with `400` naming each conflicting key, since none of them can apply to an unsandboxed launch; `POST /api/v1/sessions` refuses it the same way. The check reads the request as the caller sent it, before the server folds a top-level `sudo` or its host defaults into the sandbox. Until 2026-12-02 such keys were accepted and dropped.

    _Approved 2026-12-02 by ZK (SBP-M3 REST and OTel amendments)._

  - `mode`: Sandbox operating mode
    - `"dynamic"` (default): Interactive path approval - first access to non-allowed paths prompts for approval
    - `"static"`: Read-only with blacklists, no interactive gating; refused with `400` for an agent launched over ACP
  - `allow-network`: Enable internet egress via slirp4netns
    - Omitted: the profile's value, which is on for `local` ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still has `false`)
    - `false`: Loopback-only networking
    - `true`: Outbound internet access enabled
  - `containers`: Allow rootless containers inside the sandbox
    - `true` (default): Enables `/dev/fuse`, delegated cgroup subtree, and pre-allowed storage directories. Agents commonly need containers (e.g. to run dev environments or build containers), so this is permissive by default.
    - `false`: Containers disabled.
  - `vm`: Allow VMs inside the sandbox
    - `true` (default): Allows running VMs with QEMU user-mode networking.
    - `false`: VMs disabled.
  - `allow-kvm`: Expose `/dev/kvm` for VM hardware acceleration (only effective when `vm` is enabled).
    - `true` (default on Linux hosts with `/dev/kvm` present): Hardware acceleration available.
    - `false`: Forces VMs to use software emulation only.
  - `debug`: Enable debugging/ptrace inside the sandbox
    - `true` (default): Debuggers can attach to sandbox processes — required for agents that drive debuggers as a tool.
    - `false`: ptrace disabled.
  - `rw-paths`: Array of paths to bind-mount read-write (e.g., `["/home/user/project"]`)
  - `overlay-paths`: Array of paths to mount as overlayfs for apparent writes without modifying host. ☐ Proposed (pending the operator's review): needs `mode: "static"`, as `blacklist-paths` does; another posture, or an agent launched over ACP, is refused with `400`, naming the setting, the entry and the mode that applies it. Each entry must be an absolute path, by the rules of `blacklist-paths`. `POST /tasks` and `POST /sessions` both make these checks, those for `ro-paths` and `read-only-workspace` included. A stored session whose sandbox names a list its launch would not apply is neither branched nor resumed (`400`), and a schedule's stored task is rejected when it fires. Refused in either mode, since neither list reaches the launch: an orchestrated task (`taskExecutor.engine` other than `native`), a run of a task's operation (a script or a workflow), an approved call of a connector's own server, and a session on a cloud VM image, which fails with the refusal before the VM is started. A server on macOS or Windows refuses both lists in either mode, since its agents' sandbox applies neither.
  - `blacklist-paths`: Array of paths hidden from the sandbox (e.g., `["/home/user/.ssh", "/home/user/.gnupg"]`): a directory is covered by an empty one, a file by an empty file. An `rw-paths` or `ro-paths` entry or the workspace below a hidden directory keeps its own class ([Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md), "Path classes nested in a hidden path"). Needs `mode: "static"`, the only posture that hides: a task with `blacklist-paths` in another posture is refused with `400`. Each entry must be an absolute path without a `.` or `..` component and not `/`; a `~` is not expanded (the agent's `HOME` is a managed directory, not the caller's), so `"~/.ssh"` is refused with `400`. Linux sandbox only; refused with `400` for an agent launched over ACP.
  - `ro-paths`: Array of paths bound read-only onto themselves, sealed after the writable areas are opened, so nothing the agent runs can change them; below a `blacklist-paths` entry each stays readable while its siblings are hidden, which is how one session is shown its own directory of a root holding every session's data. Each entry must be an absolute path (the rules above). Linux sandbox only; refused with `400` for an agent launched over ACP.
  - `read-only-workspace`: `true` binds the session's workspace read-only onto itself, sealed after the writable areas are opened, so nothing the agent runs can change it; `rw-paths` outside it stay writable. For a session that reads a repository and only reports (an investigation): with `mode: "static"` the agent then writes only to its `rw-paths`, the private `/tmp` and its own managed home. Linux sandbox only (`ah agent start --read-only-workspace` refuses a launch without it); refused with `400` for an agent launched over ACP, whose launcher carries no sandbox posture.
  - How the posture reaches the agent: `mode`, each `rw-paths` entry, `read-only-workspace`, each `blacklist-paths` entry, each `overlay-paths` entry and each `ro-paths` entry are passed to the session's launcher (`--sandbox-mode`, `--mount-rw`, `--read-only-workspace`, `--blacklist`, `--overlay`, `--mount-ro`), for every agent except one launched over ACP (`ah acp client`). Before the per-task tool allow-list was added they were stored on the session and never passed, so every launcher session ran in the dynamic posture whatever the task said; `blacklist-paths` was accepted and never passed until 2026-11-18, so nothing it named was hidden.
  - `POST /api/v1/sessions` refuses `blacklist-paths`, `ro-paths`, `read-only-workspace: true`, `mode: "static"`, `overlay-paths`, an `mmap-exec-policy` other than `allow`, `mmap-exec-allowlist` and a `profile` other than `local` and `disabled` with `400` for an agent launched over ACP, naming every such key, before anything is stored.
  - On an enrolled executor (☐ Proposed 2026-12-26): a session placed on one (every session of a hosted deployment, its sub-sessions and branches included, a single-user hub's task placed through `agentHarbor.executorId` or `requires`, and a continuation launched on an executor with `POST /sessions/{id}/continuations/launch`, judged by its source session's sandbox) is refused with `400`, naming the key, when its sandbox sets `blacklist-paths`, `ro-paths`, `read-only-workspace: true`, `mode: "static"`, `overlay-paths`, an `mmap-exec-policy` other than `allow`, `mmap-exec-allowlist` or a `profile` other than `disabled`, because the executor's launch carries no sandbox and the session runs with only the executor's own isolation (a VM of its own only where the executor runs each session in a guest, `enrollment.session-runtime = "guest"`); the refusal says what the caller can do instead.
  - In a task without an agent (☐ Proposed, pending the operator's review): a native task whose `agents[]` starts no session has no session to keep its sandbox, and its operations and sub-sessions would run without it. Such a task is refused with `400`, naming every such key, when its sandbox sets `blacklist-paths`, `overlay-paths`, `ro-paths`, `rw-paths`, `read-only-workspace: true` or `mode: "static"`. Name an agent, or remove the keys.
  - `tmpfs-size`: Size limit for isolated `/tmp` tmpfs mount (e.g., `"256m"`, `"1G"`). Default: host-relative (below).
  - `limits`: Resource limits via cgroups v2: `pids-max`, `memory-max`, `memory-high`, `cpu-max`, `io-max`. Default values are **policy** rather than contract — clients that care about exact limits should specify them explicitly in the request. Tests in particular SHOULD pass the full `limits` block so they are resilient to default-policy changes.
  - Omitted `tmpfs-size` and `limits` keys are resolved at task creation against the executor host's capacity by the [host-relative resource defaults](../Configuration.md#host-relative-resource-defaults), the same resolution the local CLI uses; the session record carries the resolved values. Explicit values are kept.

- `allowedTools` (optional): the **per-task tool allow-list**. See [Per-task tool allow-list](#per-task-tool-allow-list) below.

- `completionCriteria` (optional): the files that must exist and the validator command that must pass for the task's sessions to complete. Evaluated at every turn end and every exit with status 0, against the workspace as the agent left it; a met verdict publishes `completed` (for a supervised session, through the authorized terminal action `complete`), and a not-met one is sent to the agent as a `completion.unmet` notification and the agent continues. A required path is relative to the workspace or absolute inside one of the task's `sandbox.rw-paths`. Invalid criteria, criteria for a session this server's executor does not run, and on a multi-tenant deployment any criteria with a `validator`, are refused with `400`. `POST /api/v1/sessions` takes the same field. See [Task-Completion-Criteria.md](../Task-Completion-Criteria.md).

- `secretShielding` (optional): **Outbound Secret Shielding** for the session. Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider. A request cannot turn it on: only `{ "mode": "off" }` is accepted, and a request with the mode `on` or `strict`, with `patterns: true` or with `secrets` is answered `400` before anything is created. The shield is set in the `[secret-shielding]` [configuration](../Configuration.md); see [Launches that are refused](../Outbound-Secret-Shielding.md#launches-that-are-refused).

- `fleet` is an optional field that configures multi-OS fleet execution (see [Multi-OS Testing](../Multi-OS-Testing.md)):
  - `mode`: Fleet execution mode
    - `"single"` (default): Execute on a single executor
    - `"multiOs"`: Execute with a leader and one or more followers across multiple OSes
  - `shape`: OS requirements with min/max counts. The server selects available executors matching these constraints.
    - Each OS key (`linux`, `macos`, `windows`) can specify:
      - `min`: Minimum required executors (hard requirement, task fails if unmet)
      - `max`: Maximum executors to use (soft limit)
    - Example: `{ "linux": { "min": 1, "max": 2 }, "macos": { "min": 1 } }` requires at least 1 Linux and 1 macOS
  - `requiredHosts`: Specific hosts that MUST participate (hard requirement, task fails if unavailable)
  - `optionalHosts`: Specific hosts to include if available (soft requirement)
  - `leader`: Leader selection configuration
    - `os`: Preferred OS for leader (Linux recommended for CoW snapshot support)
    - `host`: Specific host to use as leader (takes precedence over `os`)
  - When both `requiredHosts` and `shape` are specified, the shape is filled with available hosts after required hosts are assigned
  - If the fleet requirements cannot be satisfied, the server returns `409 Conflict` with details on unmet requirements

- `taskExecutor` (optional): Configures the task execution engine:

  ```json
  "taskExecutor": {
    "engine": "agent-harbor",
    "nodejsInterpreter": "auto"
  }
  ```

  - `engine`: Execution mode
    - `"native"` (default for REST API): Execute directly — the server creates sessions and spawns agents immediately.
    - `"agent-harbor"` (alias `"ah"`, **superseded**): Launch the TypeScript Loop Driver inside the server process for orchestrated multi-phase execution. The loop driver manages the full session lifecycle: manager agent → strategy selection → implementation → review → supervisor approval. Sessions are created by the loop driver via the REST API, so `session_ids` in the response will be empty. What the loop driver did now lives in the workflow commands (`ah implement`, `ah plan`, `ah spec`, `ah research`, `ah review`) and the `ah-lib` workflow library ([Long-Horizon Task Execution §TypeScript Loop Driver](../Long-Horizon-Task-Execution.md#typescript-loop-driver-orchestration)). A hosted deployment refuses this engine with `400` naming them, before any side effect: it would run a tenant's orchestration on the hosted server.
    - `"manager-harness"` (alias `"mh"`, experimental): Orchestrated execution via the Manager Harness — an LLM-driven coordinator that uses the REST API to spawn and supervise sessions. Coexists with `"agent-harbor"` as an alternative loop strategy; see [Long-Horizon Task Execution §Manager Agent Execution Modes](../Long-Horizon-Task-Execution.md#manager-agent-execution-modes) for the relationship between the two engines. In a hosted deployment the harness runs on the organization's executor, not in the server. The task gets one placed session, and its executor runs the `manager-harness` agent against the hosted API with a task-scoped SDK token delivered with the command ([Hosted-Tenant-Isolation.md §Engines](../Hosted-Tenant-Isolation.md#engines)).
  - `nodejsInterpreter` (optional): Node.js interpreter for the loop driver
    - `"auto"` (default): Try Electron first, fall back to system `node`
    - `"electron"`: Use bundled Electron binary
    - Path string: Use specific Node.js binary

  Note: the iterative-planning feature (see [`../Iterative-Planning.md`](../Iterative-Planning.md)) is implemented entirely on the prompt side. The CLI / TUI / WebUI surfaces substitute the outer-agent prompt template into the request's `prompt` field; no special `mode` discriminator or property bundle is required on the REST request.

Response `201 Created`:

```json
{
  "task_id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "session_ids": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
  "status": "queued",
  "links": {
    "self": "/api/v1/sessions/01HVZ6K9T1...",
    "events": "/api/v1/sessions/01HVZ6K9T1.../events",
    "logs": "/api/v1/sessions/01HVZ6K9T1.../logs"
  }
}
```

Note: `task_id` is a stable identifier for the task as a whole. A single task may spawn multiple sessions (e.g., multi-agent or multi-OS). Use `task_id` to query task-level endpoints such as feedback, milestones, and progress.

Note: When multiple agent configurations are specified or when agent configurations have `count > 1`, multiple sessions are created and `session_ids` will contain multiple IDs.

When `fleet.mode: "multiOs"` is specified, the response includes fleet assignment:

```json
{
  "task_id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "session_ids": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
  "status": "queued",
  "fleet": {
    "leader": {
      "name": "linux-build-01",
      "os": "linux",
      "assignment": "required"
    },
    "followers": [
      { "name": "macos-arm64-01", "os": "macos", "assignment": "shape" },
      { "name": "windows-11-01", "os": "windows", "assignment": "optional" }
    ]
  },
  "links": {
    "self": "/api/v1/sessions/01HVZ6K9T1...",
    "events": "/api/v1/sessions/01HVZ6K9T1.../events",
    "logs": "/api/v1/sessions/01HVZ6K9T1.../logs"
  }
}
```

Fleet assignment types:

- `required`: Host was specified in `requiredHosts`
- `shape`: Host was assigned to satisfy `shape` requirements
- `optional`: Host was specified in `optionalHosts`

Response `409 Conflict` when fleet requirements cannot be satisfied:

```json
{
  "type": "https://docs.agent-harbor.com/errors/fleet-requirements-unmet",
  "title": "Fleet requirements cannot be satisfied",
  "status": 409,
  "detail": "Required minimum of 1 macOS host but none available",
  "requirements": {
    "unmet": [{ "os": "macos", "required": 1, "available": 0 }],
    "unavailableHosts": [
      { "name": "macos-arm64-01", "reason": "busy", "currentSession": "01HVZ..." }
    ],
    "availableHosts": [
      { "name": "linux-build-01", "os": "linux", "status": "available" },
      { "name": "linux-build-02", "os": "linux", "status": "available" }
    ]
  }
}
```

Notes:

- `repo.mode` may also be `upload` (use pre‑signed upload flow) or `none` (operate on previously provisioned workspace template).
- `runtime.type` may be `local` (no container) or `disabled` (explicitly allowed by policy).

##### Task Execution Workflow

The server implements a sophisticated task execution workflow designed for performance and incremental builds:

1. **Snapshot Cache Management**: The server maintains a global LRU cache of filesystem snapshots for each repository and recent commit. Snapshots are created after a full build and test cycle completes successfully.

2. **Workspace Provisioning Logic**:
   - When a task starts, the server first checks if a snapshot exists for the task's starting commit
   - If a snapshot exists, it's mounted as the workspace for the agent
   - If no snapshot exists, the server acquires a global mutex to prevent concurrent provisioning, checks out the starting commit, and runs `ah agent start` directly (which will create the initial snapshot)
   - Once the agent process starts, the mutex is released since the agent handles snapshot creation

3. **Configuration Policy**:
   - The server supports sandbox configuration per-request via the `sandbox` field, allowing clients to specify security isolation requirements
   - Omitted request-level sandbox fields are resolved by the server at task creation time. Memory defaults use the selected executor host's reported physical memory; explicit request values are preserved.
   - Server-level minimum security policy may still reject or constrain requests that weaken required isolation.
   - Server administrators can enforce minimum security requirements through server configuration that cannot be weakened by client requests

4. **Agent Command Integration**:
   - Tasks are executed using `ah agent record --session-id <id> -- <agent_command>`
   - The agent command is constructed as `ah agent start --agent <type> --cwd <workspace_path> --from-snapshot <snapshot_id> --non-interactive --prompt <task_prompt>`
   - When a cached snapshot is available, `--from-snapshot <snapshot_id>` enables fast workspace restoration
   - Configuration parameters are forwarded: `--config <server_config>` is added to both the record and start commands
   - Process output is captured by the recorder and stored in the database

5. **Starting Points and Snapshot Cache**:
   - Workspace baselines (clean clone, clean build, dirty capture) are managed as **starting points** with a dedicated lifecycle, storage backend, and cost-based selection policy. See [Session-Starting-Points.md](../Session-Starting-Points.md) for the full design, including the three starting-point types, environment models (ephemeral vs long-lived), and the cost model used to pick among cached baselines.
   - The REST surface for managing starting points lives at `/api/v1/starting-points/*` (see [Starting Points](#starting-points)). On task creation the server resolves an appropriate starting point — either a pre-existing one matching the requested repo + commit + build flavour, or a fresh one created on demand — and provisions the task workspace from it.
   - The cache is global across all repositories managed by the server with per-repository quotas; LRU eviction keeps the cache within configured disk limits. Snapshots are keyed by `(repoUrl, baseCommit, kind)` where `kind` is one of `clean-clone`, `clean-build`, or `dirty` (per [Session-Starting-Points §Starting Point Types](../Session-Starting-Points.md#starting-point-types)).

#### Per-task tool allow-list

`allowedTools` bounds what the session's agent CLI may do, independently of the
sandbox. It is an array of strings in the agent CLI's own vocabulary.

- **Absent** (the default): the launch is as it always was. The launcher starts
  the agent CLI with its permission prompts bypassed (for Claude Code,
  `--dangerously-skip-permissions`), so the agent holds every tool its CLI has
  and the sandbox is the only bound.
- **Present**: the agent CLI runs with exactly these tools, its prompts are NOT
  bypassed, and a call the list does not allow is refused without asking
  anyone. `[]` allows no tool at all.
- **Supported agents**: an agent whose launcher maps the list onto the CLI's own
  allow-list (`AgentSoftware::supports_tool_allow_list`; today `claude`). A
  task that sets `allowedTools` for any other agent, or names no agent, or has a
  blank entry, is refused with `400` before any row exists: a list that was
  accepted and then ignored would run the agent with every tool while the
  caller believed it bounded.
- **Where it is refused**: only this server's own native launch carries the
  list to the agent, so a task is refused with `400` when it would be launched
  somewhere that does not: a session placed on an enrolled executor (hosted or
  single-user placement; `PullRpcRequest::ExecuteAgent` has no field for it),
  and a `task_executor.engine` other than `native` (an orchestrated task
  starts its sub-sessions itself). A session under a list is not delegated to
  a remote REST executor (a target that predates the field would drop it), and
  a continuation of one is not launched on an executor
  (`POST /sessions/{id}/continuations/launch`); a continuation registered after
  it already ran is a record and launches nothing.
- **Work it spawns stays under it**: work that would start in the task without
  the list is refused with `400`: an SDK sub-session (`POST
/tasks/{id}/sub-sessions`), a task-graph node, an operation, a branch started
  with the task's token, an SDK `ask` and a session added to the task. Hidden
  and read-only paths of the task's `sandbox` are held to the same rule
  ([A task with limits of its own](../Task-Orchestration-SDK.md#a-task-with-limits-of-its-own)).
  A person's branch or fork of a session inherits its parent's list and is
  refused onto an executor or to an agent that cannot enforce it. A dormant
  session's relaunch renders the same sandbox and list flags as its first
  launch.
- **The session reports it**: `GET /api/v1/sessions/{id}` carries
  `allowedTools` as the server applies it, so a dispatcher can read back the
  authority the session runs under. It survives admission (the request rebuilt
  from an execution profile keeps it; a profile cannot set or widen it) and a
  dormant session's relaunch.

For **Claude Code** an entry is a built-in tool name (`Read`, `Grep`, `Glob`,
`Bash`, …), a permission rule `Tool(specifier)` (`Edit(./report/**)`,
`Edit(//srv/report/**)` for an absolute path), or an MCP tool
`mcp__<server>__<tool>`. The launcher maps the list onto three Claude Code
options at once, because none of them alone bounds a session
([Claude Code permissions](https://docs.claude.com/en/docs/claude-code/iam#configuring-permissions)):

| Claude Code option                                                                      | Set to                                                                             | Why                                                                                                                                                                                                        |
| --------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--tools`                                                                               | the built-in names the list mentions; an `Edit(...)` rule also makes `Write` exist | a built-in not named is not offered to the model at all                                                                                                                                                    |
| `permissions.allow` in the process `--settings` document, with `defaultMode: "dontAsk"` | every entry, verbatim                                                              | which calls are allowed; a rule's specifier scopes it (Claude Code checks `Write` against `Edit` rules)                                                                                                    |
| `--permission-mode dontAsk`                                                             |                                                                                    | a call no rule allows is refused, never prompted                                                                                                                                                           |
| `--setting-sources ""`                                                                  |                                                                                    | no settings file is loaded, so a user or project `permissions.allow` (a developer's home, a `.claude/settings.json` in the repository the agent works on) cannot widen the list                            |
| `--strict-mcp-config`                                                                   |                                                                                    | MCP servers come only from the session's own `--mcp-config` (below), not from a user-scope `.claude.json` or a repository's `.mcp.json`, so an `mcp__<server>__<tool>` entry names a server the task chose |

Operator passthrough after `--` that could widen the list
(`--dangerously-skip-permissions`, `--permission-mode`, `--allowedTools`,
`--tools`, `--settings`, `--setting-sources`, `--add-dir`, `--mcp-config`, …)
is refused. Measured with Claude Code 2.1.310 against a real `ah server` and a
scripted model: with `["Read","Grep","Glob","Edit(//<report dir>/**)"]` and a writable
workspace, a scripted model's `Write` outside the report directory and into
the workspace was refused, `Bash` answered "No such tool available", and the
report was written.

**MCP tools on the list come from the task's Extensions.** An Extension's MCP
servers (`extensions.with`) reach a Claude Code session through the session's own
MCP configuration: the server writes them into an owner-only file in the
session's private directory, passes it to the launch as `--mcp-config`, and the
launcher merges it with Agent Harbor's own servers into the `--mcp-config` file
it writes under the agent's home. The task's `extensions` are stored with the
session, and every launch builds that file from them: the first launch, and a
relaunch after the session was parked (a rate-limit wait parks it and removes
the file) or after the server restarted. A relaunch whose Extensions cannot be
delivered (one is no longer installed, or the stored request cannot be read) is
refused with that reason rather than run without them. A relaunch resolves the
stored request again against the Extension store of that moment. The store
holds one installed copy of each Extension and a request resolves to it by name
(`load_resolved`), so a relaunch loads whatever copy is installed then: an
Extension updated between a session's launches is relaunched at its new
version, and one removed refuses the relaunch. A session recorded before its
task's `extensions` were stored with it has no stored request and relaunches without
Extensions. A branch or fork of a session does not inherit its parent's
Extensions (`issues/2026-10-29-a-branch-or-fork-of-a-session-does-not-inherit-its-parents-extensions.org`).
Nothing is written into the workspace, so a repository's own `.mcp.json` is never
rewritten or removed, and a session under a list, which loads no project file,
still has the Extension's tools. Each server keeps the name its manifest gives
it, so `mcp__<that name>__<tool>` names its tools on the list. Measured with
Claude Code 2.1.310 against a real `ah server` and through `ah agent start`,
with a scripted model (`just t_only_the_sessions_mcp_servers_reach_an_allow_listed_agent`): under
`["Read","mcp__probe__probe"]` the Extension's `probe` answered, its unlisted
tool was refused without asking, and no server planted in the operator's user
configuration, the repository's `.mcp.json` or the session home started or was
offered, while each planted server Claude Code reads did reach the same launch
without a list. `--setting-sources ""` and `--strict-mcp-config` each keep those
servers out alone (removing either one left the result unchanged; removing both
let the user configuration's and the repository's servers start and be offered).

**A task's Extensions are delivered or the task is refused.** A task whose
`extensions` name an Extension that cannot be resolved, loaded or materialized is
not started: the session fails with that reason (`failure_reason`, and an
`error` event), and its agent never runs. The server no longer starts such a
task without the Extension.

#### List Tasks

- `GET /api/v1/tasks?status=running&workspace_path=/home/user/project&limit=50&offset=0`

Returns the task records visible to the current tenant. Filters are optional:

- `status`: task status filter.
- `workspace_path`: prefix filter for workspace paths.
- `limit`: maximum records to return, 0 to 10000.
- `offset`: pagination offset.

The server reads the sessions only of the tasks it returns, or of those a
filter must examine, never every session of the tenant: an unfiltered page
costs the same however long the tenant's history is.

Response `200 OK`:

```json
{
  "tasks": [],
  "total": 0,
  "next_page": null
}
```

#### Get Task

- `GET /api/v1/tasks/{id}`

Returns full task details including loop driver metadata when available.

Response `200 OK`:

```json
{
  "id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "prompt": "Fix the login bug",
  "loop_type": "ONE_OFF",
  "loop_state": null,
  "iteration": 0,
  "status": "running",
  "workspace_path": "/home/user/project",
  "session_count": 2,
  "created_at": "2026-04-25T10:00:00Z",
  "updated_at": "2026-04-25T10:05:00Z",
  "links": {
    "self": "/api/v1/tasks/01HVZ6K9T1...",
    "sessions": "/api/v1/tasks/01HVZ6K9T1.../sessions",
    "events": "/api/v1/tasks/01HVZ6K9T1.../events"
  },
  "phase": "implementation",
  "executive_summary": "Working on milestone M2: implementing auth flow",
  "elapsed_ms": 300000
}
```

Optional fields (present only when available):

- `phase`: Current execution phase from the loop driver's `loop-state.json` file. Values: `manager`, `implementation`, `coordination`, `review`, `supervision`, `planning`, `completed`, `failed`, `paused`. Absent for one-off tasks or before the loop driver starts. (The `manager` phase covers what older drafts called the "startup" phase — i.e., the Manager Agent bootstrapping the task; see [Manager-Agent.md](../Manager-Agent.md) for the role definition.)
- `executive_summary`: Human-readable summary of task progress from the loop driver. Absent when not written by the loop driver.
- `elapsed_ms`: Milliseconds elapsed since `created_at`. Server-computed.

In a hosted deployment the loop-driver fields (`loop_state`, `iteration`,
`phase`, `executive_summary` and the loop-state session ids) are read from
`.ah/loop-state/loop-state.json` in the task's workspace on the task's
executor, with a bounded wait (5 s), and so are `GET /api/v1/tasks/{id}/sessions`
(with `task-config.json`) and `GET /api/v1/tasks/{id}/features`
(`feature-catalog.json`). An executor that is not connected or does not answer
leaves them absent and the route still answers `200`. `GET /api/v1/tasks` never
reads them in a hosted deployment
([Hosted-Tenant-Isolation.md §The server's own filesystem](../Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).

Response `404 Not Found` when the task does not exist.

#### Stream Task Events

- `GET /api/v1/tasks/{id}/events`

Streams Server-Sent Events for the task's current sessions. The server replays
historical session events first, ordered by event timestamp, then follows live
session event broadcasters for sessions known when the stream is opened.

Each SSE frame uses event type `session`; the `data` payload is the public
session-event JSON shape with task-level attribution fields added:

```json
{
  "type": "log",
  "level": "info",
  "message": "Running focused test",
  "timestamp": 1783328483163,
  "task_id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "session_id": "01HVZ6M2..."
}
```

The stream accepts the same durable history cursor style as session SSE:

- `after`: skip replay events with cursor ids less than or equal to this value.

Response `404 Not Found` when the task does not exist.

<a id="session-continuation-transitions-and-forks"></a>

#### Get Task Sessions (DAG)

- `GET /api/v1/tasks/{id}/sessions`

Returns the directed-acyclic graph of sessions that belong to a task — every Manager, Implementation, Coordinator, Reviewer, Supervisor, Research, and Planning session ever spawned for this task, with their parent edges and compaction continuations. Used by the WebUI's [Session Navigator dropdown](../WebUI-PRD.md#task-details-page) and the [Live Agents Row](../WebUI-PRD.md#active-agents-row--manager-popup).

Response `200 OK`:

```json
{
  "taskId": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "sessions": [
    {
      "id": "01HVZ6K9T1...",
      "role": "manager",
      "iteration": null,
      "status": "running",
      "startedAt": "2026-04-25T10:00:00Z",
      "endedAt": null,
      "parentSessionIds": [],
      "continuesFrom": null,
      "prompt": "Implement OAuth2 authentication"
    },
    {
      "id": "01HVZ6K9T2...",
      "role": "implementation",
      "iteration": 1,
      "status": "completed",
      "startedAt": "2026-04-25T10:05:00Z",
      "endedAt": "2026-04-25T10:45:00Z",
      "parentSessionIds": ["01HVZ6K9T1..."],
      "continuesFrom": null,
      "prompt": null
    }
  ],
  "total": 2
}
```

Field semantics:

- `role`: one of `manager`, `implementation`, `coordinator`, `reviewer`, `supervisor`, `research`, `planning`, or `null` for sessions whose role is not assigned by the loop driver. (Older drafts also listed `startup` as a distinct role; it has been collapsed into `manager` per [Manager-Agent.md §Relationship to the Start-Up Agent](../Manager-Agent.md#relationship-to-the-start-up-agent).)
- `iteration`: loop iteration number this session belongs to (1-based). `null` for sessions created outside the iteration loop.
- `status`: `SessionStatus` enum — `queued`, `provisioning`, `running`, `pausing`, `paused`, `resuming`, `stopping`, `stopped`, `completed`, `failed`, `cancelled`, `finished`, `reclaimed`, `interrupted`. `stopped` is a deliberate stop and `interrupted` an execution lost without anyone deciding it (a crash, a lost host or recorder, a reboot's or logout's `SIGTERM`); both are dormant and resumable ([Session-Activity-States.md § A stop or a lost execution does not end a session](../Session-Activity-States.md#a-stop-or-a-lost-execution-does-not-end-a-session), [§ How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12)). `finished` and `reclaimed` are the resource axis: `finished` means the work ended while this session's resources are still held, and `reclaimed` means they were released with no outcome recorded. Both are terminal — a client that waits for a terminal status must leave on either — and only `finished` still holds its substrate. See [Agent-Session-Supervision.md § 2.1](../Agent-Session-Supervision.md) for the taxonomy.
- `parentSessionIds`: array of parent session ids in the DAG. Empty for roots; multiple entries for merge nodes (e.g., a supervisor merging implementation + parallel reviewers).
- `continuesFrom`: id of the session this one continues from after a context-window compaction. Distinct from `parentSessionIds` — continuations are the _same logical session_ in a fresh context window, not a fork.
- `prompt`: original launch prompt for this session if available. `null` for sessions whose prompt was derived from another session's output.
- `forkedFrom`: optional durable fork point for sessions created by `POST /api/v1/sessions/{id}/branch`, containing `parentSessionId`, optional `momentId`, the resolved snapshot reference, and optional AgentHarborFS branch id.
- `agentharborfsBranchId`: optional AgentHarborFS branch backing this session's writable fork workspace.
- `baseSnapshot` / `headSnapshot`: optional snapshot anchors for session diffs and fork DAG display.

Response `404 Not Found` when the task does not exist.

#### List Sessions

- `GET /api/v1/sessions?status=running&projectId=storefront&page=1&perPage=20`

Response `200 OK` includes array of sessions and pagination metadata. Each session represents one agent-software/model pair working on a task.

Keyset pages (Hub Hot-Path Performance L4): the list is ordered newest first,
by `startedAt` and then `id`, both descending. `after=<cursor>` returns the
`perPage` sessions after the one the cursor names, in place of `page` and
`offset`. A request that combines it with either, or with `perPage=0`, is
refused with `400`, and so is a value that is not a cursor. Every
`nextPage` names the next page this way, that of a page asked for by
`page` or `offset` too (`[status:approved]`, below). The cursor is opaque. It narrows the
list within the caller's organization and team, and never widens it. A
page costs the same wherever it is in the list: the server reads the
organization's index from the cursor on, never the sessions before it.
`total` still counts the whole list. A session created or deleted while a
reader walks the pages moves no later page: it is either before the cursor
or listed in order.

Reads and their snapshots `[status:approved]`. Approved by the operator on
2026-12-11 (relayed by agent-upgrades); built by Hub Hot-Path Performance
HHP-M11. Each page is read in a read transaction of its own, whose database
snapshot lasts only as long as that page's read: the count and the rows it
reads. No snapshot is held from one page to the next. A keyset page, and a
page asked for by `offset` or `page` that reads only its own rows, reads for
the same short time wherever it is in the list. A page that reads the
sessions before it too reads longer the further down the list it starts, and
holds its snapshot, and with it the write-ahead log's checkpoint, for that
long. That is why a page asked for by `offset` or `page` names the next page
by keyset: a reader that follows `nextPage` pays for such a read once, not
on every page. Each answer is logged at info as `session list answered` with
its `path`: `keyset` (a page after a cursor), `window` (a page asked for by
`offset` or `page` that read only its own rows), `prefix` (a page that read
the sessions before it too) or `roster` (answered from the roster of active
sessions).

`status` `[status:proposed]` (FES-REQ9,
[issue](../../issues/2026-11-27-the-session-list-cannot-serve-a-large-fleet-status-running-times-out-a-status-list-answers-nothing-and-page-1-takes-ten-seconds.org);
proposed by the FES-M2 driver 2026-11-27, awaiting approval):

- **Values.** One session status, or several separated by commas
  (`status=running,queued`), each spelled as the session object spells it.
  A session matches when its status is any of them.
- **Unknown values.** A value that is not a session status, an empty entry
  included, is refused with `400` naming it, never answered with an empty
  list a client could not tell from "no such session".
- **`total`.** It counts the whole list, the same on every page whatever
  `perPage` is: the sessions the server stores, plus the newest 1,000
  sessions that exist only as a recording (the window a reader pages
  through). It is not the count one page happened to read.
- **`nextPage`.** It is a path with its query, not a page number:
  `/api/v1/sessions?after=<cursor>&perPage=50`, with the request's filters
  repeated. A client follows it as given.

Filters by who a session is `[status:proposed]`
([issue](../../issues/2026-11-17-a-cold-session-list-page-waits-on-every-listed-sessions-history-for-cache-warmth-and-the-list-has-no-handle-or-manager-filter.org)),
each combinable with the others and with paging, the total counting only the
matching sessions:

- `handle=<handle>`: the sessions shown with that handle (`handle` below,
  [Session-Handles.md](../Session-Handles.md) SH-REQ6). A full handle
  `<qualifier>:<name>` matches that scope's sessions; a name, written `@<name>`
  or bare, matches it in every scope. The session holding it now and those that
  held it last (`"superseded": true`) all match, so a tmux window's sessions are
  listed together. A child session, shown with its parent's handle and
  `.<suffix>`, holds no handle of its own and is matched by no `handle` or
  `manager` filter, its shown form included; `parentSessionId` lists it. A
  full handle's qualifier compares case-insensitively, as the resolver
  compares it. A value that is not a
  handle or a name (SH-REQ2) is refused with `400`.
- `manager=<manager>`: the sessions whose handle's name ends in `@<manager>`,
  the manager that launched them on a home fleet (Session-Handles.md D4:
  `<window>@<manager>`). The value is the part after `@`, a name of SH-REQ2
  without `@`; any other is refused with `400`.
- `parentSessionId=<id>`: the sessions that name `<id>` among their
  `parentSessionIds`: its direct children (the session DAG of
  [CLI/session.md § ah session children](../CLI/session.md#ah-session-children--ah-session-tree)).
  The id is matched exactly.

A server that stores no handles (a PostgreSQL store, until
[Session-Handles milestone M7](../../milestones/2026-11-06-Session-Handles.milestones.org))
matches no session by `handle` or `manager`. A server older than these
filters ignores them and answers the unfiltered list, so a client checks each
returned item against the filter it sent (every item carries `handle` and
`parentSessionIds`).

**Session Object Structure:**

Each session object includes:

- `id`, `status`, `prompt`, `repo`, `runtime`, `agent`, `delivery`, `createdAt`, `updatedAt`
- `parentSessionIds`: (optional) Array of parent session IDs for DAG topology. Empty/absent for root sessions, single entry for branches, multiple entries for merge nodes (e.g., supervisor merging impl + reviews).
- `continuesFrom`: (optional) Session ID this session continues from due to context window compaction. Distinct from `parentSessionIds` — continuations are the same logical session, not a fork.
- `forkedFrom`: (optional) Durable fork point for snapshot-backed session branches.
- `agentharborfsBranchId`: (optional) AgentHarborFS branch backing this session's writable fork workspace.
- `baseSnapshot` / `headSnapshot`: (optional) Snapshot anchors for the session branch.
- `allowedTools`: (optional) The task's tool allow-list as the session's launch applies it ([Per-task tool allow-list](#per-task-tool-allow-list)). Absent when the task set none: the agent then holds every tool of its CLI.
- `description`: (optional) The one-line label the operator gave the launch (`--description`), shown by `ah session list` and `show`. Absent when the launch had none.
- `handle`: (optional) The session's handle, the name it is quoted by ([Session-Handles.md](../Session-Handles.md) SH-REQ1, SH-REQ6): `{ "scope", "qualifier", "name", "display" }`, where `scope` is `host`, `workspace`, `project` or `org`, `qualifier` names the scope's instance (the device name for `host`), and `display` is always the full form `<qualifier>:<name>` (`nixos-ci-bare-002:webui-term-links@agent-upgrades`). A client that shows sessions of one scope only may shorten it to `@<name>`. A child session (`<parent>.<suffix>`, such as an `ah review` reviewer, whose parent is a session of the store) has no handle of its own and is shown with its parent's followed by `.<suffix>`. A session that holds a handle of its own is shown with it, so a dotted id whose head names no session (an imported `foo.bar`) shows its own handle. `"superseded": true` is present when the session no longer holds the handle (it moved to another session with `--replace`, or was claimed after the session ended), which the session keeps in its record. Absent for a session written before handles existed. Inbox items carry the same `handle` on their `session`, and the inbox `label` names a session with a handle by it (`<display> · <title>`).
- `withheld`: (optional) The fields this server does not know because the machine running the session withholds them — `workspace` (its path), `prompt`, `vcs` — for a session registered by another machine's daemon (`PUT /api/v1/sessions/{id}/direct`). A withheld field is empty or `null`, never a placeholder. Absent when nothing is withheld.
- `failure_reason`: (optional) Why a `failed` session failed, or why an `interrupted` session's agent exited with a non-zero code no stop explains (operator decision, 2026-11-12: such an exit is `interrupted`, [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12), decision 2), in words for a person: what `ah session show` prints as `Failure:`. An `interrupted` session carries the same field whatever lost its execution: it is the first error that execution recorded, so one lost another way shows the exit its recorder reported when it reported one (`agent exited with status 143 (SIGTERM)` after a reboot's `SIGTERM`), and none when nothing was recorded (a daemon's startup mark). Absent for every other status, and cleared where a later execution starts or the session shows it recovered: a `queued`, `provisioning`, `resuming`, `running` or `paused` status, a `session_resumed` event or a local resume attempt (the one definition of an execution's start, [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12), decision 2), so an earlier execution's reason never explains a later one's end. It is the first error the session recorded since then: a task refused before it started ([its Extensions](#create-task--session), for one), an error the agent reported (a turn its model rejected), or the agent's exit. A tool's output is never the reason, although the daemon logs a tool's stderr at error level: a log that names the tool execution it belongs to (`tool_execution_id`) is the tool's, not the session's. An agent whose recorder reports a non-zero exit status `N` gives its session the reason `agent exited with status N`, whether the session ends `interrupted` (a crash, as above) or `failed`. When `N` is `128 + S` for one of the standard signals `S` that end a process on the host running the agent (`SIGTERM`, `SIGKILL`, `SIGSEGV`, `SIGINT`, ...), the signal is named, as in `agent exited with status 143 (SIGTERM)`: that is the shell's report of a process the signal ended. It is a convention, not proof, because an agent can also exit with such a status itself, so the number is always kept. An agent whose recorder saw no exit status at all (its terminal closed first) reads `agent ended without reporting an exit status`. The exit is also logged as `[exit] status=N`. A recorder that reports no exit status (the passthrough recorder) records no such error; on a single-user server the session detail then reads the reason of a `failed` or `interrupted` session from the launch's stored report (`ah session report`), when it has one and that report was finished after the session's latest start (a resume does not rewrite the report, so a resumed session later interrupted with no error of its own does not show the earlier execution's failure). An earlier error stays the reason, because it is the more specific one.
- `cost`: (optional; items of this list only, not `GET /api/v1/sessions/{id}`) the figure behind the compact cost chip of a task card or list row (the chip is approved by the operator on 2026-11-14; its freshness is the `card` level of the session watch stream, [Session watch streams](#session-watch-streams), approved 2026-11-17): `{ "apiEquivalentMicroUsd", "realMicroUsd", "realApproximate" }`, the three fields of `cost` in [Session Usage Summary](#session-usage-summary) with their names, units and meaning (`ah_rest_api_contract::SessionListCost`), for the same usage records. It is present only when the summary's `usageSource` is `true` and the caller may read the session's usage records as [Session Usage Summary](#session-usage-summary) authorizes; otherwise it is absent and a client shows no chip. The server reads it from a per-session ledger it keeps up to date as usage records arrive, so a page of items costs no re-reading of a session's history. It changes only when a record is counted, so it is as fresh as the list, which a client already reads again for the status of its cards, and it takes no stream and no request per card. Between reloads it is refreshed by the `card` level of the session watch stream ([Session watch streams](#session-watch-streams)), which carries the same `cost` for that card.
- `recent_events`: Array of the last 3 events for active sessions (for SSR pre-population)
  - Only included for active sessions (`running`, `queued`, `provisioning`, `paused`)
  - Empty array `[]` for completed/failed/cancelled sessions
  - Format matches SSE event structure (see Event Types below)

Example session with recent events:

```json
{
  "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "status": "running",
  "prompt": "Fix authentication bug",
  "repo": { ... },
  "runtime": { ... },
  "agent": { ... },
  "recent_events": [
    { "type": "thought", "thought": "Analyzing authentication flow", "ts": "2025-09-30T17:10:00Z" },
    { "type": "tool_use", "tool_name": "read_file", "tool_args": {"target_file": "src/auth.ts"}, "tool_execution_id": "tool_exec_01H...", "status": "started", "ts": "2025-09-30T17:10:02Z" },
    { "type": "tool_result", "tool_name": "read_file", "tool_output": "File read successfully", "tool_execution_id": "tool_exec_01H...", "status": "completed", "ts": "2025-09-30T17:10:05Z" },
    { "type": "file_edit", "file_path": "src/auth.ts", "lines_added": 5, "lines_removed": 2, "ts": "2025-09-30T17:10:10Z" }
  ],
  ...
}
```

**Purpose:** The `recent_events` field enables SSR to pre-populate active task cards with the last 3 events, ensuring cards never show "Waiting for agent activity" and maintain fixed height from initial page load.

#### Stream Session PTY

- `GET /api/v1/sessions/{id}/pty`

Streams PTY backlog followed by live terminal output for a session. Events are Server-Sent Events with `event: pty` and JSON payloads:

- `type: "terminal"`, `encoding: "base64"`, `data`: base64-encoded bytes, `timestamp` (ms)
- `type: "terminal_resize"`, `cols`, `rows`, `timestamp`

Auth: same as other session endpoints (API key/JWT/tenant scoped). Intended for follower terminals and dashboards that do not use ACP.

The backlog has two sources: the bounded in-memory backlog the server keeps
while it relays the session, and the session's `recording.ahr`. They are
joined by PTY byte offset: whatever lies in front of the in-memory backlog (all
of it after a server restart, or what the in-memory cap evicted) is replayed
from the recording, and every byte is sent once, in order, whichever source it
came from. The recording is read incrementally, never loaded whole. The
server looks for `<id>/recording.ahr` in its own recordings directory
(`--recordings-dir`: its sessions' `events.ahr` and executors' uploads) and
then where the sessions it launches write it (`AH_HOME/recordings`, else the
platform state directory). The two are resolved separately and differ by
default on a daemon without `AH_HOME` (Linux and Windows).

For an ended session the recording is the whole stream, and the stream closes
after it instead of waiting for live output that cannot come. A live stream
closes after the session's exit (the final `PtyExit`). This is also how a
client renders an ended session's terminal: the terminal WebSocket refuses an
ended session with `409 no_live_execution`.

`/pty` is **read-only** and lossy-by-design (SSE, JSON-wrapped, no upstream
channel). Interactive attachment uses the WebSocket endpoint below.

#### Attach Session Terminal (interactive)

- `WS /api/v1/sessions/{id}/terminal?mode=rw|ro&backlog=screen|<bytes>|none&cols=&rows=`

The bidirectional, `tmux attach`-shaped counterpart to `/pty`, and the single
endpoint behind both `ah session attach` ([CLI.md](../CLI.md)) and the WebUI /
Electron terminal panel. It works regardless of which machine in the fleet is
running the session.

**Framing.** Binary WebSocket messages carrying the session-socket follower
protocol verbatim — length-prefixed SSZ `TaskManagerMessage` frames, the same
bytes a local follower exchanges over the recorder's UNIX session socket
(`crates/ah-passthrough-protocol`). Client→server frames are `Keystrokes`,
`Resize`, and `Ping`; server→client frames are `PtyData`, `Resize`, `Pong`,
`CommandChunk`, and `ExitStatus`. The server does not translate, re-wrap, or
inspect frame bodies, so the protocol has exactly one definition and a new
frame type needs no server change.

**JSON framing** (no `framing=binary`; the WebUI / Electron panel). Text
messages, one JSON object each. Server→client: `{"type":"hello","mode":"rw"|"ro","reason"?}`
first, then `{"type":"resize","cols","rows"}`, `{"type":"pty","encoding":"base64","data"}`
and `{"type":"exit","code"}`. Client→server: `{"type":"input","encoding":"base64","data"}`
(keystrokes or a paste, verbatim) and `{"type":"resize","cols","rows"}` (the explicit
"Fit agent to window" only). A client ignores a `type` it does not know.

**Mode.** `mode=rw` (default), `mode=ro` (alias `observer`), or `mode=auto`:
read-write when the caller holds `executor.attach_terminal`, else read-only
(a caller who may not even watch is still refused). For a connected server's
session the daemon asks that server to type and attaches read-only when it
answers `403`. The browser uses `auto`; the CLI keeps `rw`, whose refusal is
the `403` below. `hello.reason` says why an `auto` attachment is read-only.
Any other `mode` value is read-only.

**Backlog `screen`** (the default) with the JSON framing is a **screen
snapshot**, not a byte tail, wherever the serving side keeps a terminal model
of the session (the server's `TaskSocketHub` for sessions it relays — local
and direct sessions — and, after Live-Upgrades LU-M3, the recorder's session
socket of a placed session). The binary framing of a local session keeps the
retained frames by default until LU-M3 settles how `ah session attach`
repaints the user's own terminal; it is painted from a snapshot when it names
`backlog=screen`, as `ah session view` does (it draws into a terminal model
of its own, which the retained frames would start mid-stream). A binary
snapshot is preceded by a `BacklogFloor` at the PTY offset it stands at, when
known, and a binary follower painted from one is repainted from a fresh one,
as the JSON one is, when it lags or the stream moves. A snapshot is
a `PtyResize` to the agent's grid, then one `PtyData` that resets the terminal
(`ESC c`) and repaints up to 500 lines of scrollback, the visible screen, the
alternate screen, the cursor (position and visibility), the drawing
attributes and the input modes (application cursor and keypad, bracketed
paste, mouse protocol and encoding, focus reporting). The model is fed from
PTY offset 0; when the server joined the stream late (it restarted, or the
recorder skipped bytes), or its recorder never announced the agent's
terminal size (a recorder older than that announcement, whose model would
lay the output out on a default 80x24 grid), it is rebuilt for the attach
from `recording.ahr` up to the in-memory backlog's floor, then the backlog.
When neither is possible the retained frames are sent, as before, and the
server logs a warning when they start mid-stream. The builder is
`ah_recorder::screen_snapshot`, shared by every serving side; what it does not
restore is listed in WebUI-PRD.md ("Snapshot on attach"). A snapshot's JSON
`pty` frame carries `"snapshot": true` and, when known, the PTY `offset` it
stands at. Output a reconnecting recorder resends that the snapshot already
holds is not sent again. A JSON follower of a session relayed from the hub
that falls behind the live stream, or sees the recorder's stream move
(`BacklogFloor`), is sent a fresh snapshot rather than a gap or a duplicate.

**Routing.** The server resolves the session's executor row:

- If the authoritative recorder is local to the server process, it connects to
  that session socket directly.
- Otherwise it opens an `AttachSessionTerminal` stream over that executor's
  existing QUIC enrollment channel
  ([Executor-Enrollment.md §6.3](../Executor-Enrollment.md#63-service-definition-pattern))
  and becomes a byte-pump between the WebSocket and the QUIC stream. The
  executor needs no public address and no inbound port — the enrollment channel
  is already established outbound.

**Semantics.** Backlog is replayed before live frames so the attaching terminal
paints the current screen; closing the socket detaches without affecting the
session; reattaching replays and resumes; multiple concurrent attachments are
supported with output fan-out, interleaved input, and a PTY sized to the
smallest attached viewport. These are specified normatively under
`AttachSessionTerminal` in Executor-Enrollment.md §6.3 — this endpoint is a
transport for them, not a second definition.

**Auth.** Standard session auth, plus the `executor.attach_terminal` permission
for `mode=rw` (§3.4.1 of Executor-Enrollment.md); `mode=ro` requires only
`executor.read_logs`. Read-only is re-enforced at the executor, which drops
`Keystrokes` frames on a read-only stream rather than trusting the edge. Every
attach — allow and deny — appends a `policy_decision_log` row.

Errors: `404 session_not_found`, `409 no_live_execution` (the session has
ended; use the recording replay endpoints), `403 attach_forbidden`,
`503 executor_unreachable` (the executor is `Lost`/`Reaped`; the response names
the machine and its last-seen time).

#### Commands Handed to a Person

Built (ICH1 D6). The actions of an `interactive_command` inbox item
([§ Inbox](#inbox)) on the command it names: a command the session's recorder
took over, which the agent (`ah agent ask-user`) or the fallback routing handed
to a person
([Agent-Anti-Halting.md § Handing a command to a person](../Agent-Anti-Halting.md#handing-a-command-to-a-person)).

- `POST /api/v1/sessions/{id}/commands/{commandId}/keys` types the person's
  keys into the command's terminal. Body: `{"data": "<base64>"}`, the bytes a
  terminal sends, verbatim (Enter is `\r`, Ctrl-C is `\x03`), 1 to 16384 of
  them. The command's pseudo-terminal does the rest, as it does for a person
  at a terminal: Ctrl-C is `SIGINT`, and a prompt that turned echo off
  (`sudo`, `ssh`) shows nothing of what is typed. Answer `200`
  `{"commandId", "bytes"}`. The keys are the person's, not the agent's: they
  start no deadline (the command's is suspended while it is with the person)
  and are not an agent action for the fallback routing.
- `POST /api/v1/sessions/{id}/commands/{commandId}/kill` terminates the
  command and its tree. No body. Answer `200` `{"commandId", "survivors"}`,
  where `survivors` lists the pids still alive after the termination sequence
  (empty on success), reported rather than hidden. The item closes with
  `command_returned` `killed`, and the agent's `ah agent notifications` says
  the command "was terminated by Agent Harbor while with a person".
- `POST /api/v1/sessions/{id}/commands/{commandId}/hand-back` is "Hand back to
  the agent". No body. Answer `200` `{"commandId", "handedOverAtMs",
"autoTerminateInSecs"}`: the hand-over that ended (its time, from which the
  inbox named the item) and the restarted deadline. It is the recorder's own
  hand-back, the operation its control endpoint has always taken for it, so
  the transitions are those of every hand-back: `command_returned`
  `handed_back`, the agent's `command.returned` line on `ah agent
notifications`, and the full
  timeout counted from the hand-back, after which the deadline rule of
  "After a hand-back" applies.
- `GET /api/v1/sessions/{id}/commands/{commandId}/pty` is the command's PTY
  stream, the item's `command.pty`. Read-only; the keys route types. Watching
  never blocks typing: the recorder serves at most 16 streams per session and
  counts them apart from the other routes, so open streams never take the
  capacity the keys, kill and hand-back routes use (`503 too_many_watchers`
  below).
- `GET /api/v1/sessions/{id}/subprocesses` lists every live backgrounded /
  taken-over subprocess managed by the session's Anti-Halting Monitor (the
  recorder's `BackgroundProcessManager`). Answer `200`
  `{"sessionId", "recorderAvailable", "subprocesses": [{ "id", "pid", "command", "takenOver", "hasTerminal", "withPersonSinceMs", "terminalWsPath", "ptySsePath", ... }]}`.
- `GET /api/v1/sessions/{id}/subprocesses/{commandId}/terminal` upgrades to a
  bidirectional WebSocket attached directly to a taken-over interactive
  subprocess's pseudo-terminal (via the recorder's background control
  endpoint). `{commandId}` accepts the `cmd-…` id, a unique prefix, or the
  subprocess OS PID. Reuses the exact permission gating (`mode=auto|rw|ro`),
  JSON framing (`hello`, `resize`, `pty`, `exit`, `input`), and
  `?framing=binary` (`TaskManagerMessage` length-prefixed SSZ) protocols
  spoken by `WS /api/v1/sessions/{id}/terminal` and the WebUI `<TerminalPanel>`,
  forwarding operator keystrokes (`TerminalInput`, with redacted `PersonKeys`)
  and resize events (`ResizeTerminal`) directly into the subprocess PTY while
  streaming live screen output back to the browser.

Both ids are single percent-encoded path segments. `{id}` takes a handle, as
every `/sessions/{id}/…` route does. `{commandId}` is the `cmd-…` id of the
item's `command.id`, resolved as `ah agent` resolves one: the exact id, else
a unique prefix of one.

**Only a command with a person.** Keys, kill and hand-back act only on a
command that is with a person. One that is the agent's is refused with
`409 not_with_person`, and nothing reaches it: the agent drives its own
commands with `ah agent send-keys` and `ah agent kill`. Each action is one
request to the recorder, which checks and acts in one step, so a command handed
back a moment before never receives the person's keys. The PTY stream reads
any taken-over command on a pseudo-terminal, as `ah agent pty-snapshot` reads
it.

**Errors.** A JSON body `{"code", "message"}`:

- `404 session_not_found`: no session the caller may address has the id.
- `404 command_not_found`: the session's recorder has no background process
  with the id. A command that ended (it exited, or was killed) leaves the
  recorder once its item is closed, and is then this.
- `409 ambiguous_command`: the id is a prefix of more than one.
- `409 not_with_person`: the command is the agent's (keys, kill, hand-back).
- `409 command_ended`: the command has ended and the recorder is closing it.
- `409 no_terminal`: the command has no pseudo-terminal to stream (`pty`).
- `400 bad_request`: the keys body is not `{"data": "<base64>"}` with 1 to
  16384 bytes.
- `503 too_many_watchers` (`pty`): the recorder already streams 16 terminals
  of the session's commands, the limit it keeps for streams; `message` says
  so. The stream is refused at once rather than queued. It opens again once
  another stream of the session ends: its client goes away (the recorder
  notices within a keep-alive, 5 seconds) or its command's terminal closes.
  Streams are counted apart from every other request, so open streams never
  make keys, kill or hand-back fail.
- `503 recorder_unreachable`: no recorder of the session answers on this
  server's host: the session has not started a recorder or has ended, or it
  runs on another machine (an enrolled executor, a connected server). Also
  when the recorder answered but could not serve the request (its
  anti-halting monitor has stopped, or it speaks another protocol version);
  `message` quotes why. ☐ Relaying these four routes to a recorder on another
  machine is not built.

**How the server reaches the command.** Through the recorder's background
control endpoint, the socket `ah agent send-keys`, `kill` and `ask-user` use
(`ah_background_proc::control`, `<state base>/run/background/<sessionId>.sock`;
[Agent-Anti-Halting.md § Handing a command to a person](../Agent-Anti-Halting.md#handing-a-command-to-a-person)
lists its operations). The server resolves the socket from its own state base,
which the recorders it launches inherit, so it reaches the recorders on its
own host. The recorder's control link to the server (`TaskManagerMessage`,
used by `/input` and `/interrupt`) is not used: it carries no answers, and
these routes need the recorder's (refused, and why). Each action is one
request answered at once; nothing waits for the person or the command.

**Permissions.** As `POST /api/v1/sessions/{id}/input`: the caller must be able
to address the session (tenant-scoped, `{id}` resolved as above). The routes
are not in the Manager token allowlist, so a Manager credential is refused
(`403`): typing into, killing or handing back a command that waits for a person
is the person's (AAH-REQ5). A session capability token is refused, as on every
route outside the data and session-tool routes, so the agent cannot type into a
command it handed to a person through these routes. The PTY stream has the
permissions of `GET /api/v1/sessions/{id}/pty`.

**The PTY stream.** The session's own streams (`/pty`, `/terminal`) carry the
agent's terminal, not a taken-over command's. A taken-over command runs on a
terminal whose master the recorder's background manager holds
(`ah_background_proc::TerminalSession`), and its output reaches only that
manager's screen model. What existed for it was `pty-snapshot`: the rendered
lines of the screen at one moment, text only. A terminal panel needs what that
lacks: a stream of the command's output bytes as they are written, a repaint
of the current screen with its attributes and cursor, the end of the command,
and a connection that stays open (the control endpoint answered one request per
connection and closed it). The recorder's terminal model now takes watchers,
and the control endpoint serves a watch as a stream (`watch_terminal`). The
route relays it in the frames of `GET /api/v1/sessions/{id}/pty`, so a client
decodes it with the same code:

- `event: pty`, `{"type": "terminal_resize", "cols", "rows", "timestamp"}`
  first: the command's terminal size;
- then `event: pty`, `{"type": "terminal", "encoding": "base64", "data",
"snapshot": true, "timestamp"}`: the current screen (its visible contents,
  attributes, cursor and input modes, without scrollback), which a terminal
  that was just reset paints as the command shows it;
- then one `event: pty`, `{"type": "terminal", "encoding": "base64", "data",
"timestamp"}` per chunk the command writes, in order, with nothing lost
  between the screen and the first chunk;
- `event: command_ended`, `{"commandId"}`, when the command's terminal closes
  (it exited, was killed, or the session ended); the stream then ends.

A follower that falls 256 chunks behind is dropped: the stream ends without
`command_ended`, and a client that reconnects is painted from a fresh screen.
Keep-alive comments are sent every 15 seconds.

**Keys stay out of every transcript.** The person's keys are written to the
command's terminal and nowhere else: no session event, no recording
(`recording.ahr`), no log line or tracing field at the server or the recorder,
and no line on the agent's `ah agent notifications` carries them, and their
debug representation is redacted.
What reaches those places is what the command itself writes, as for any
output: a prompt that echoes shows the answer on the screen, on the PTY stream
and in the item's `lastOutput`, and a password prompt with echo off shows
nothing (test `rest_keys_kill_hand_back_and_pty_stream`).

#### Get Session

- `GET /api/v1/sessions/{id}/configuration` → `SessionConfiguration { sessionId, teamId?, workspaceId?, document, origins, fragments }`: the database configuration the session resolves — the organization's layer, the team layer of the team it runs under, and the DB workspace layer of the workspace its task named (`workspace.id` on task creation) — merged at their precedence positions. `origins` names, for each dotted key, the winning scope (`db-org`, `db-team`, `db-workspace`), and `fragments` the owning fragment. This is the resolution the server's own session consumers read (the Extensions materialized at launch). The session's visibility rule is `GET /api/v1/sessions/{id}`'s.

- `GET /api/v1/sessions/{id}` → session details including current status, workspace summary, recent events, and change statistics.

  **`{id}` takes a handle.** On a single-user server, the `{id}` of every `/api/v1/sessions/{id}/…` route accepts what `GET /api/v1/sessions/resolve` accepts (below): an exact session id, a full handle, a short handle or an id prefix, percent-encoded or not (`/api/v1/sessions/nixos-ci-bare-002:review-2`, `/api/v1/sessions/%40review-2`). The reference is read before routing and replaced by the id it names, so every route and its authorization see that id. A reference naming more than one session is decided once the caller is authenticated, among the candidates the caller may address, as the resolve route decides it: one such candidate is the session the route serves, several answer `409` with those candidates, and none answers `404`. One naming nothing reaches the route as sent and meets its ordinary `404`. A reference the server could not read because its store failed (a busy or unavailable database) still reaches the route as sent, which may serve it or refuse the caller, but the route's `404` is then answered `503 Service Unavailable`: a store that cannot answer has not shown that the reference names nothing `[status:proposed]` ([issue](../../issues/2026-11-17-ah-session-show-by-handle-hangs-on-a-loaded-hub-and-a-failed-path-resolution-answers-404.org)). A `404` for a reference that was replaced by an id (the session is one the caller may not address) names the reference as sent, never the id it was replaced by. Three routes take the id exactly as sent and never resolve it, because a machine addresses its session there by the id it chose: `PUT /api/v1/sessions/{id}/direct` and the recording uploads `POST …/recording/append` and `POST …/recording/finalize` (a daemon resumes an upload from the acknowledgements these return, so no other recording route is part of it). The recording read routes (`GET …/recording`, `GET …/recording/moments`, `POST …/recording/seek`, `GET …/recording/history`) resolve the reference like every other route. A canonical UUID id (with or without a child suffix) is used as given with no lookup. A multi-tenant server does not resolve `{id}` references yet (its store claims no handles until [Session-Handles milestone M7](../../milestones/2026-11-06-Session-Handles.milestones.org)); its resolve route answers exact ids and id prefixes.

- `GET /api/v1/sessions/resolve?ref=<reference>` → the session a reference names ([Session-Handles.md](../Session-Handles.md) SH-REQ7), tried in this order:
  1. an exact session id;
  2. a full handle `<qualifier>:<name>`;
  3. a short handle `@<name>`, or a bare name that holds an `@`, matched in every scope the caller can see;
  4. a session id prefix of at least 4 characters, by the rule of [CLI/session.md § Session id prefixes](../CLI/session.md#session-id-prefixes) (an abbreviated UUID matches case-insensitively; a prefix with `.` matches segment-wise; one without prefers top-level sessions).

  A handle whose name ends in `.<suffix>` that no session holds whole names the child `<holder>.<suffix>` of the session holding the rest (`host:review-2.corner-cases`).

  Response `200 OK`: the session as `GET /api/v1/sessions/{id}` shows it, with `"superseded": true` when the reference was a handle with no live holder: it resolves to the session that held it last, whose binding was released or which has ended. Response `409 Conflict` when it names more than one session: `{ "code": "ambiguous_session_reference", "message", "candidates": [{ "id", "handle" }] }`, each candidate with its full handle. A short handle is ambiguous when two scopes' live sessions hold it; when exactly one live session holds it, that one is the answer even if other scopes held it before. Response `404` when it names nothing the caller may address. Tenant-scoped like the other session routes, and a candidate outside the caller's selected team is left out as the `{id}` routes would refuse it.

  `terminalStatusPersisted` (boolean, this endpoint only): whether the session's durable row already holds the terminal status `status` reports. While a row is not terminal, `status` reports the latest status event, and a session's end reaches its event log about a second before the server has torn the session down and written the row ([Session-Lifecycle.md](../Session-Lifecycle.md)). A client that keeps a record of the finished session (its conversation export) takes it once this is `true`, not at the first terminal status it reads.

  `manager` (this endpoint only; _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._): the session's `manager` block (`autoAnswerTiming`
  and the other timing settings) as the server stores it, the row's copy first,
  with `workspaceMandate`: what this server's reading of the Manager's mandate covers for
  the session, `{ "state": "read", "categories": [...] }` or
  `{ "state": "unreadable", "reason": "..." }` (approval: pending; not a
  conversation's `mandate`;
  [Manager-Agent.md → The mandate and the consent rule](../Manager-Agent.md#the-mandate-and-the-consent-rule)).
  An evaluation scheduler on another server reads the mandate's verdict and the
  timing mode from here when it evaluates the session's item, since an inbox
  item may not carry them
  ([Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler),
  "Sessions on other servers").

  **Response includes change statistics for completed sessions:**

  ```json
  {
    "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "status": "completed",
    "prompt": "Fix authentication bug",
    "repo": { ... },
    "agent": { ... },
    "createdAt": "2025-01-01T11:00:00Z",
    "updatedAt": "2025-01-01T12:15:00Z",
    "completedAt": "2025-01-01T12:15:00Z",
    "changes": {
      "files_changed": 3,
      "lines_added": 42,
      "lines_removed": 18
    },
    "recent_events": [ ... ]
  }
  ```

  **Purpose:** The `changes` field provides aggregated file change statistics for TUI completed/merged task cards to display VS Code-style summaries like "3 files changed (+42 -18)". Only included for completed sessions.

#### Stop / Cancel

- `POST /api/v1/sessions/{id}/stop` → graceful stop (agent asked to wrap up).
- `DELETE /api/v1/sessions/{id}` → force terminate and cleanup. The session is deleted only once its cancellation (stopping the agent, releasing its workspace) has succeeded; a cancellation that fails answers `500` and leaves the session in place, so the `DELETE` can be retried rather than reporting a session gone whose workspace is still held. It is the only way to abandon a session: the inbox has no dismiss action. An optional JSON body `{ "reason": "..." }` (`DeleteSessionRequest`) names why; no body, an empty body, `{}`, `{ "reason": null }` and a blank reason (only whitespace) delete without a reason, and any other body is `400 Bad Request` with nothing deleted; a deleted session leaves every channel (the session list and detail, the inbox, session search and the chat history), a recording-only session included, and is not created again (a direct session's re-registration and recording upload answer `410 Gone`, below); a deleted sub-session's reason is published, as unverified text, to its parent as its `session.finished` when the deleting caller can see that parent (operator decision NI-OD6, 2026-11-10; [Session-Activity-States.md § Abandoning a session is deleting it](../Session-Activity-States.md#abandoning-a-session-is-deleting-it)).

#### Interrupt the Current Turn

_Proposed 2026-11-30 (Note 727; gap (a) of a client's session-driving gap
analysis), awaiting approval of the text. The operator approved building it
on 2026-11-30 (Note 731) and will review this text and the code in the
landing queue._ A client that drives a session needs the
"Esc to interrupt" of an agent's own terminal: stop the turn the agent is
working on and keep the session. Today no route does this. `stop` and
`DELETE` end the session. The ACP gateway's `session/cancel` stops the
session's task. `POST /api/v1/sessions/{id}/input` with `keystrokes` or an
`acp_request` only writes a log line.

- `POST /api/v1/sessions/{id}/interrupt` interrupts the agent's current
  turn. The session stays. The agent returns to its prompt, as after
  "Esc to interrupt", and the session waits for its next prompt (an
  `awaiting_input` of kind `turn_ended`).
  - **How.** The server sends the session `InterruptTurn`, and the session
    interrupts the agent the way the agent's own front-end does:
    - An agent driven over ACP: the session's ACP client opens a
      turn-control link on the task manager's socket
      (`RegisterTurnControl`, in every launch mode, the one-turn REST
      launcher included). On `InterruptTurn` it sends the agent the ACP
      `session/cancel` notification for its session. The agent's answer,
      `stopReason: cancelled`, ends that turn like any other: the session
      reads `paused` (idle, repromptable), not `cancelled`.
    - An agent in a terminal: the session's recorder takes `InterruptTurn`
      over its control link and types the agent's interrupt keys
      (`AgentSoftware::interrupt_keys`: `Escape` for Claude Code and
      Codex) as a person's input. The server sends it only when the agent
      has interrupt keys; otherwise the answer is `not_interruptible`.
    - The turn-control link is preferred when the session has one.
  - **Not yet:** a direct session is to be interrupted by its origin,
    down the origin's reverse stream (request kind `interrupt`), as a
    prompt to it is delivered; until that relay is built it is answered
    `no_recorder`. A passthrough session (`ah <agent>` through the
    passthrough control bridge) does not type the keys yet: the bridge
    does not know its agent, and logs the interrupt instead. Its answer
    still reads `accepted: true`, because the bridge took it.
  - **Answer.** `200` with
    `{"sessionId", "accepted", "reason"?, "message"?}`. `accepted: true`
    means the recorder took the interrupt, not that the agent stopped. The
    agent's return to its prompt shows on the session's event stream. When
    nothing took the interrupt, `accepted` is `false` with a `reason`:
    - `not_running`: the session has no turn under way;
    - `no_recorder`: no recorder of the session is connected;
    - `not_interruptible`: the agent has no known way to be interrupted.
  - **Permissions and consent.** The same as `POST
/api/v1/sessions/{id}/prompt`: the caller must be able to prompt the
    session, and the handler checks a Manager's consent as for a prompt
    (`continue`). The route is not in the Manager token allowlist, which
    the operator decides, so a Manager's credential is refused (`403`)
    until it is added there.
  - The route is in the published contract's session-driving routes
    (§ Health and Version).

#### Pause / Resume

- `POST /api/v1/sessions/{id}/pause`
- `POST /api/v1/sessions/{id}/resume`

#### Switch Session Account

Approved 2026-11-05 (operator); the strategy field approved by the operator on
2026-11-12. The switch can name an automatic strategy, because the account
picker offers one **Auto** entry per strategy
([ASTR-REQ1](../Remote-LLM-Proxy-Account-Selection.md#astr-req1)).

- `POST /api/v1/sessions/{id}/account-switch` with
  `{ "target_account"?: string, "strategy"?: string }`
  → `200 { "previous_account", "account", "strategy"? }`. Switches the session's
  LLM account now. `target_account` names the account; `strategy` names the
  automatic strategy that chooses it (`strategy` is echoed when the choice was
  automatic); with neither, the strategy is `balanced`, the default. `auto` is
  accepted as an alias of `balanced` and echoed as `balanced`. Both together,
  or a `strategy` the proxy host does not serve, is `400` (`unknown_strategy`
  lists the names it serves, `balanced`, `highest-limit` and `round-robin`).
  `409 { "reason": "pinned" | "no_alternate" | "target_not_permitted", "message" }`.
  Semantics in
  [Remote-LLM-Proxy-Account-Selection.md § Operator-initiated switch](../Remote-LLM-Proxy-Account-Selection.md#operator-initiated-switch).
  - A body of `{}` or no body at all is the default switch (`balanced`). The
    `400` bodies are `{ "error": "unknown_strategy" | "target_and_strategy" |
"invalid_request", "message", "strategies": [...] }`; `strategies` lists the
    names the proxy host serves, `balanced`, `highest-limit` and `round-robin`.
    A `target_account` is a bare account name of the proxy host's registry
    (1-64 letters and digits, with single `-` or `_` between them), not an
    `<agent>:<name>` label.
  - `[status:proposed]` `target_not_permitted` also answers a target that is limited or unhealthy,
    that the proxy host does not hold, or that already is the session's
    account; `no_alternate` answers a strategy that finds no permitted account
    other than the session's own that is not limited.
  - `[status:proposed]` The proxy performs the switch, so the route answers only for a session a
    remote proxy of the caller's organization serves (the hub holds its
    capture session from the proxy's usage records). `404` for a session that
    does not exist or that the caller may not act on (never told apart), `401`
    with no credential, `503 holder_unreachable` when no proxy is polling for
    the session, when the proxy no longer holds its capture session, or when
    the session is served by this host's own capture (local MITM) which has no
    remote proxy to switch, `504 holder_timeout` when the proxy does not
    answer in 60 seconds, `502 holder_error` for an answer the hub's checks
    refuse, and `429` (`Retry-After`) when another switch of the session is in
    progress. The hub records the switch as the session event
    `SessionAccountSwitched` (reason `operator`) and in the session's account
    lineage once the proxy has performed it.
  - The proxy reaches the hub, not the other way: it long-polls `GET
/api/v1/llm-proxy/switch-requests[?wait=0..30]` and answers each switch on
    `POST /api/v1/llm-proxy/switch-requests/{id}` with its service token
    (scope `llm-usage:write`, the token its usage feed uses), as for
    [the context breakdown's asks](#context-breakdown).

#### Account Picker Items

Approved 2026-11-12 (operator), for the account picker of the TUI and the
WebUI ([Credentials-Management.md § Account picker](../Credentials-Management.md#account-picker)).

- `GET /api/v1/account-picker?agent=<agent>[&sessionId=<id>][&repo=<url>]`
  → `200` `AccountPickerItems`. It answers what the picker lists, so every
  client shows the same items and the same reasons.
  - `agent` (required) is the agent type whose accounts are listed.
  - `sessionId` (optional) is the session being switched: the repository LLM
    policy that applies is the session's, `current` marks its account and
    `pinned` says whether it was launched with a named account. The caller
    needs what `POST .../account-switch` needs for that session.
  - `repo` (optional, for a launch with no session yet) is the repository whose
    LLM policy applies. With neither, only the agent's own limits and status
    count.
- Shape (camelCase):

```json
{
  "agent": "claude",
  "pinned": false,
  "strategies": [
    {
      "name": "balanced",
      "title": "Balanced (default)",
      "description": "Prefers preferred accounts, then weighs load, health and usage windows",
      "default": true
    },
    {
      "name": "highest-limit",
      "title": "Highest limit",
      "description": "The account with the most headroom first",
      "default": false
    },
    {
      "name": "round-robin",
      "title": "Round robin",
      "description": "The least recently used account first",
      "default": false
    }
  ],
  "accounts": [
    {
      "account": "work",
      "plan": "Claude Max 20x",
      "authMode": "subscription",
      "current": true,
      "headroom": { "window": "5h", "remainingFraction": 0.64 },
      "resetsAtMs": 1762503600000,
      "disabled": null
    },
    {
      "account": "personal",
      "plan": "Claude Pro",
      "authMode": "subscription",
      "current": false,
      "headroom": { "window": "5h", "remainingFraction": 0.0 },
      "resetsAtMs": 1762504320000,
      "disabled": {
        "reason": "limited",
        "message": "5-hour limit, resets in 12m",
        "untilMs": 1762504320000
      }
    }
  ]
}
```

- `strategies` lists the strategies the serving component offers, the default
  first, then `highest-limit` and `round-robin`. `accounts` lists every account of the agent the caller may
  see, in the order of the account limits page
  ([Account-Limits-Dashboard.md](../Account-Limits-Dashboard.md)).
- `headroom` is the account's binding window (the one with the least remaining
  share) and `resetsAtMs` that window's reset; both are `null` when the account
  has no reading. They come from the account-limits data and are never
  invented.
- `disabled` is `null` for an account the operator can choose, and otherwise
  `{ "reason", "message", "untilMs"? }` with `reason` one of `limited` (a window
  at its limit, with `untilMs` its reset), `policy` (the repository LLM policy
  does not permit it), `current` (it is the session's account now) or
  `unavailable` (signed out, inactive or encrypted; `message` says which). A
  client shows `message` and may not offer the account for choosing.
- Errors: `401` without credentials; `404` for a session the caller may not see
  or that does not exist; `400` without `agent`.

#### Create Task / Session: the account of a launch

Approved 2026-11-12 (operator). An entry of `agents[]` may carry the launch's
account choice in its `settings` map: `account` (an account name, the REST
counterpart of `--account NAME`, which pins the launch to it) or
`accountsStrategy` (a strategy name, the counterpart of `--accounts-strategy`);
at most one of them. Neither means `balanced`; `accountsStrategy: "auto"` is
accepted as an alias of `balanced`. The choice is per entry, so a task
with several agents can name several accounts. How the choice binds is
[Credentials-Management.md § Account Selection in `ah agent start`](../Credentials-Management.md#account-selection-in-ah-agent-start).

A task's agent gets its account from the same selection as every other mode
(approved 2026-11-12 by ZK;
[ACP.md § Credentials](../ACP.md#credentials)): the executor starts the agent
with `ah <agent>` (`ah acp client` for `acp`, `ah agent start` for the
internal types), which runs the selection, remote or local, before the agent
process starts and binds the choice to the task's session.

#### Create Task / Session: a one-off provider key

A key no registered account owns (`llmProvider.apiKey`, or a provider key in
the launching environment) is held in the vault for the session's recovery
([Agent-Session-Supervision.md §3.1 rule 3](../Agent-Session-Supervision.md#31-what-a-launch-records-and-when-it-becomes-live)).

_Manager decision 2026-12-10, pending the operator's review._ When the vault
is locked, task creation is refused with `423 Locked`. The vault is checked
before the task row is written, so a refused creation leaves no task,
session, obligation, workspace or process:

```json
{
  "type": "https://docs.agent-harbor.com/errors/vault-locked",
  "title": "Vault locked",
  "status": 423,
  "code": "vault-locked",
  "detail": "The vault is locked, so the launch's one-off key cannot be held for recovery. Unlock the vault and retry; nothing was started."
}
```

_Manager decision 2026-12-19, open to the operator's veto._ With
`supervision.retain-one-off-keys` off, a locked vault does not refuse the
creation: the key will not be held, so the task is created and the response
warns `one-off-key-retention-disabled`.

_Operator decision 2026-12-10._ On a device with no vault, or with
`supervision.retain-one-off-keys` off, the task is created without retaining
the key, and the `201 Created` response carries a warning that the session
cannot recover unattended.

_Operator decisions 2026-12-18._ The warning is an entry of the response's
`warnings` array:

- `warnings` (optional): array of `{ "code", "message" }`. `code` is
  `one-off-key-not-retained` on a device with no vault, and
  `one-off-key-retention-disabled` when `supervision.retain-one-off-keys` is
  off; `message` is a sentence for the user.

_Manager decisions 2026-12-19, open to the operator's veto._ The body leaves
out `warnings` when there is nothing to warn about, so a creation with no
one-off-key warning gets the body without the field. On a device with no
vault and with `supervision.retain-one-off-keys` off, the only warning is
`one-off-key-retention-disabled`, not `one-off-key-not-retained`.

```json
{
  "task_id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "session_ids": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
  "status": "queued",
  "warnings": [
    {
      "code": "one-off-key-not-retained",
      "message": "This device has no vault, so the session's one-off key is not held for recovery. The session cannot recover unattended."
    }
  ],
  "links": {
    "self": "/api/v1/sessions/01HVZ6K9T1...",
    "events": "/api/v1/sessions/01HVZ6K9T1.../events",
    "logs": "/api/v1/sessions/01HVZ6K9T1.../logs"
  }
}
```

A supervised launch's `SupervisedLaunchReply` carries the same warnings to
the CLI, which prints each on stderr.

#### Create Task / Session: the Manager's baseline conversation

☐ Proposed (2026-11-15), for the operator; it implements the operator's decision of
2026-11-14 ([Manager-Agent.md FM-REQ36](../Manager-Agent.md#fm-req36-claude-codes-manager-sessions-are-made-by-the-proxy-fed-baseline)).
An entry of `agents[]` may carry `managerFeed` in its `settings` map:
`{ "conversation": <uuid>, "launch": "start" | "resume" | "fork", "stateDir": <absolute path> }`.
It names one process of the Manager's proxy-fed baseline conversation
([Manager-Agent.md § the proxy-fed baseline host](../Manager-Agent.md#the-seed-fixed-order-append-only-fm-req22)). The
executor hands Claude Code `--session-id <uuid>`, `--resume <uuid>` or `--resume <uuid>
--fork-session` as arguments after the launcher's `--`. Only the Manager's own launches
(launch caller `manager`) may carry it, and only for Claude Code launched natively by
this server. Any other caller, agent, an executor placement or an orchestrated engine
is a `400` that says why, and so is a value that does not parse. The setting would
otherwise let a client start, resume or fork a conversation by its id. The launch
checks the same thing again. A session whose execution contract was not admitted for
the caller `manager` is refused when it starts. This also covers
`POST /api/v1/sessions`, which has no contract, and an SDK sub-session, which never
inherits the setting.

A session that joined the Manager's task, or was branched from a Manager session, is
not refused for a `managerFeed` or `modelFallback` it carries by copy. It starts
without them
([Manager-Agent.md FM-REQ36](../Manager-Agent.md#fm-req36-claude-codes-manager-sessions-are-made-by-the-proxy-fed-baseline)).
`POST /api/v1/sessions/{id}/branch` answers `400` when the Manager's launch
configuration sets a variable the branch would lose, and names the variable and not its
value. That holds for a person's request and for one with the task's SDK token.

#### Context Breakdown

Approved by the operator on 2026-11-11
([LLM-Request-Capture.md LRC-REQ4](../LLM-Request-Capture.md#lrc-req4)). A
normal request and response, computed **on demand** by the component that holds
the request's plaintext; it is not an event and never travels on a session's
event stream.

- `GET /api/v1/sessions/{id}/context-breakdown[?requestId=<id>][&refresh=true]`
  → `200` `ContextBreakdown`. `requestId` names the request the caller wants (the
  viewer sends the id of its latest `main` usage record); without it the holder
  answers for the last `main` request that completed with usage. A request
  other than the one the holder keeps is `409`. `refresh=true` recomputes
  instead of answering from the per-`(session, requestId)` cache, at most once
  a minute per session. Content type `application/json; charset=utf-8`;
  field names are camelCase and token counts are unsigned integers.
- **Authorization.** The caller needs what reading the session's usage records
  needs ([Usage records](#logs-and-events)): for a session the hub holds a
  row for, the session's launcher on record, under the row's ordinary rules;
  for a session with no row, the user its records are bound to. Every other
  caller, and a session that does not exist, gets `404`. No credential is `401`.
- **Where it runs.** On the hub, for a session a remote proxy serves: the hub
  queues the ask for that proxy (below) and waits for its answer for at most
  60 seconds. On the daemon, for a local-MITM session: the daemon asks the
  capture wrapper (the `llm-api-proxy` process that runs the MITM and holds the
  capture), over a channel only the session's own user can open. A wrapper
  that has ended answers `body_unavailable` (`session_ended`). A session in local-MITM mode is answered only by its own device's
  daemon; the hub has no route to it (`503` `holder_unreachable`). The hub
  and the daemon hold no answer: not in a store, a cache or a log.
- **Latency.** It may take seconds (a large request is tokenized locally, and
  the holder stops at 30 seconds); a client shows a loading state. Counting
  makes no network call. At
  most one computation per session runs at once (a second ask joins it), at most
  4 per user at a time.

```json
{
  "sessionId": "ses-...",
  "requestId": "req_011CV...",
  "model": "claude-sonnet-4-5-20250929",
  "answeredAtMs": 1762500123456,
  "computedAtMs": 1762500101000,
  "window": { "tokens": 1000000, "source": "record" },
  "prompt": { "tokens": 21057 },
  "output": { "tokens": 287 },
  "counting": {
    "method": "claude-legacy-bpe",
    "estimated": true,
    "reason": "proportional",
    "scale": 0.97
  },
  "parts": [
    { "kind": "system", "tokens": 3120, "estimated": true },
    { "kind": "tools", "tokens": 9410, "estimated": true },
    { "kind": "memory", "tokens": 1850, "estimated": true },
    { "kind": "messages", "tokens": 6677, "estimated": true }
  ],
  "toolSets": [
    { "label": "built-in", "tokens": 7010, "tools": 17 },
    { "label": "mcp__playwright", "tokens": 2400, "tools": 21 }
  ],
  "files": [
    {
      "path": "src/foo.rs",
      "tokens": 3100,
      "ranges": [
        { "start": 1, "end": 200 },
        { "start": 410, "end": 460 }
      ],
      "rangesTruncated": false,
      "access": ["read", "edit"],
      "calls": 3,
      "estimated": true
    },
    {
      "path": "CLAUDE.md",
      "tokens": 1850,
      "ranges": null,
      "access": ["memory"],
      "calls": 1,
      "estimated": true
    }
  ],
  "filesOmitted": { "count": 0, "tokens": 0 },
  "otherToolResults": { "tokens": 840, "count": 6 },
  "largestItems": [
    { "kind": "toolResult", "tool": "Bash", "turn": 14, "tokens": 1900, "estimated": true },
    { "kind": "attachment", "mediaType": "image/png", "turn": 3, "tokens": 1250, "estimated": true }
  ],
  "cache": {
    "readTokens": 21054,
    "write5mTokens": 0,
    "write1hTokens": 0,
    "writeDefaultTokens": 0,
    "uncachedTokens": 3,
    "lifetime": "5m",
    "expiresInMs": 184000,
    "expired": false
  },
  "costIfColdMicroUsd": 79240,
  "priceBasis": { "tableVersion": "2026-11-05", "model": "claude-sonnet-4-5-20250929" }
}
```

- `window`: `tokens` is the effective context window; `source` is `record` (the
  usage record's `contextWindowTokens`), `catalog` (the price table) or
  `default` (200,000).
- `prompt.tokens` is the provider-reported prompt of that request (uncached,
  cache-read and cache-write input); `output.tokens` its output. `parts` always
  holds the four kinds in this order and their `tokens` sum to `prompt.tokens`
  exactly; a request that offers no tools has a `tools` part of `0`. `estimated`
  on a part, tool set, file or item is `false` only under `tiktoken` with the
  fragment counted.
- `counting.method` is `tiktoken` (OpenAI models), `claude-legacy-bpe` (Claude
  models) or `estimated` (every fragment, characters divided by 4 rounded up;
  Gemini models use it too). Counting is offline: no provider
  endpoint is called. `counting.estimated` is `true` for every method but
  `tiktoken`, and `counting.reason` says why: `proportional` (the tokenizer is
  not the model's own, so each part is a proportional share of the provider's
  exact prompt total; always so for Claude), `no_tokenizer` (the family has no
  tokenizer in the build, or its license is unsettled), `unsupported_model` (a
  model newer than the pinned tiktoken table) or `budget` (the 30-second limit
  ran out); `ok` only for an exact tokenizer. `scale` is the provider's prompt
  tokens over the sum of the counts, before the parts were rescaled; a value far
  from 1 says the count and the provider disagree.
- `toolSets` partitions the `tools` part, built-in tools in one set (`built-in`)
  and one set per MCP server (`mcp__<server>` for Claude Code's
  `mcp__<server>__<tool>` names); `tools` is the number of definitions.
- `files` is the primary content: at most 200 entries, by descending tokens.
  `ranges` are one-based, inclusive, sorted and merged, at most 64 per file
  (`rangesTruncated: true` when more existed); `null` means the lines are
  unknown or the whole file with no range to give (a memory file, a patch, a
  `Glob` listing, a `tail`). `access` is a non-empty, sorted set of `read`,
  `edit`, `write`, `search`, `list`, `patch`, `mention`, `memory`. `calls`
  counts the tool calls (or injections) that put the file in the context,
  and `tokens` sums theirs, so a file read twice counts twice. A file's tokens
  lie inside the `messages` or `memory` part, and `files` never total more than
  the two together. `filesOmitted` sums the files cut by the 200-entry bound.
- `otherToolResults` are the tool results no extractor attributes to a file.
  `largestItems` has at most 10 entries by descending tokens, each a
  `toolResult` (`tool`, `turn`) or an `attachment` (`mediaType`, `turn`),
  named by tool and turn and never by content; `turn` is the one-based index of
  the conversation turn (user message) the item belongs to.
- `cache`: the token counts are the request's usage categories (`uncachedTokens`
  is `UsageBreakdown::uncached_input`). `lifetime` is `5m`, `1h`, `default`
  (OpenAI's one automatic lifetime) or `unknown`. `expiresInMs` is the time left
  at `answeredAtMs` by the holder's own cache observation, a duration because
  the holder does not see the viewer's clock, `0` with `expired: true` once it
  has passed, and absent when the lifetime is unknown. A client counts it down
  from receipt, adding the answer's age.
- `costIfColdMicroUsd` is the API-equivalent cost in millionths of a dollar of
  the next request of this size with the cache cold: the cacheable prefix
  (cache-read plus cache-write tokens) at the write rate of the tier in use,
  the uncached remainder at the input rate, output excluded. It and `priceBasis`
  are absent, never 0, for an unpriced model.
- `answeredAtMs` and `computedAtMs` are the holder's clock (Unix ms): when this
  answer was made, and when the parts were counted (they differ when the answer
  came from the cache). The cache-state and cost fields are always recomputed at
  `answeredAtMs`.
- Nothing in the body carries request or response text. A path is cut at 1024
  bytes, the whole body is at most 256 KiB, and a holder that would exceed
  that drops the smallest files into `filesOmitted` until it fits.

**Errors** are Problem+JSON ([API Conventions](#api-conventions)) with an extra
`code`:

| Status | `code`               | When                                                                                                                                                                                                                                                                                         |
| ------ | -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `400`  | `invalid_request_id` | `requestId` is empty, over 256 bytes or has a control character; or `refresh` is not a boolean                                                                                                                                                                                               |
| `401`  | `unauthorized`       | no credential                                                                                                                                                                                                                                                                                |
| `404`  | `session_not_found`  | no such session, or the caller may not read its records (never told apart)                                                                                                                                                                                                                   |
| `409`  | `request_superseded` | `requestId` is not the request the holder keeps; the body carries `latestRequestId`, and the client asks again without it                                                                                                                                                                    |
| `410`  | `body_unavailable`   | the holder no longer has the body; `reason` is `session_ended`, `evicted` (the holder's bound or idle limit), `too_large` (over 16 MiB) or `not_captured` (no completed `main` request with usage was captured by this holder, as on a transcript-only session or after the proxy restarted) |
| `422`  | `unparseable_body`   | the held body is not a JSON request of a known provider dialect (nothing can be counted)                                                                                                                                                                                                     |
| `429`  | `too_many_requests`  | the per-user or per-session limit above, or `refresh` inside its minute; `Retry-After` names the seconds                                                                                                                                                                                     |
| `502`  | `holder_error`       | the holder answered with an error of its own, or an answer the hub's validation refused (wrong session, over 256 KiB, not the schema)                                                                                                                                                        |
| `503`  | `holder_unreachable` | no proxy is polling for this session, or the session is local-MITM and the caller reached the hub                                                                                                                                                                                            |
| `504`  | `holder_timeout`     | no answer in 60 seconds                                                                                                                                                                                                                                                                      |

A family with no tokenizer is not an error: the `200` answer is marked
`counting.estimated: true` with its `reason`. A session that ended, or whose
holder dropped the body, answers `410` for ever after; the breakdown is
available only while the capture session lives.

#### Session Usage Summary

Approved by the operator on 2026-11-14
([WebUI-PRD.md § Where the figures come from](../WebUI-PRD.md#webui-parity-data)).
The figures of a session's status row for a client that holds no price table
and no ledger rules, the WebUI: the session's cost
([LLM-Request-Capture.md LRC-REQ2](../LLM-Request-Capture.md#lrc-req2)), its
spending rate and its context occupancy
([LRC-REQ3](../LLM-Request-Capture.md#lrc-req3)), computed by
`ah_llm_cost` from the session's usage records
([Usage records](#logs-and-events)). Two routes carry it: a one-shot read for
the initial state, and a dedicated Server-Sent Events stream that pushes each
change ([Session watch streams](#session-watch-streams)). Neither is
part of the session event stream.

- `GET /api/v1/sessions/{id}/usage-summary` → `200` `SessionUsageSummary`
  (`ah_rest_api_contract::SessionUsageSummary`). Content type
  `application/json; charset=utf-8`; field names are camelCase; dollars are
  integer millionths of a dollar (`...MicroUsd`, `...MicroUsdPerHour`, as
  `costIfColdMicroUsd` is) and token counts are unsigned integers.
- **Records.** The server folds the records the session's event stream serves
  to this caller (its history and, on a session a remote proxy serves, the
  proxy's records the hub holds), each `requestId` once, into one
  `UsageLedger` and builds `SessionCost` and the occupancy from it with the
  server's price table. The answer holds no record's text.
- **Authorization.** The same as reading the session's usage records, as for
  the [context breakdown](#context-breakdown): the session's launcher on
  record under the row's ordinary rules, or for a session with no row the user
  its records are bound to; every other caller, and a session that does not
  exist, gets `404`; no credential is `401`. The answer is computed per caller
  and request and is never shared between tenants.

```json
{
  "sessionId": "ses-...",
  "asOfMs": 1762500123456,
  "usageSource": true,
  "requests": 42,
  "partial": false,
  "estimated": false,
  "unpricedRequests": 0,
  "priceTableVersion": "2026-11-09",
  "cost": {
    "apiEquivalentMicroUsd": 4210000,
    "realMicroUsd": 4210000,
    "realApproximate": true,
    "requestsWithoutReal": 3,
    "providerReportedMicroUsd": 0,
    "lineage": {
      "apiEquivalentMicroUsd": 9900000,
      "realMicroUsd": 9900000,
      "sessions": 2,
      "partial": false
    },
    "byModel": [
      {
        "key": "claude-sonnet-4-5-20250929",
        "apiEquivalentMicroUsd": 4210000,
        "realMicroUsd": 4210000,
        "requests": 42
      }
    ],
    "byRole": [
      { "key": "main", "apiEquivalentMicroUsd": 4000000, "realMicroUsd": 4000000, "requests": 30 }
    ],
    "byAccount": [
      { "key": "work", "apiEquivalentMicroUsd": 4210000, "realMicroUsd": 4210000, "requests": 42 }
    ],
    "byKind": {
      "uncachedInput": 900000,
      "cacheRead": 300000,
      "cacheWrite5m": 700000,
      "cacheWrite1h": 0,
      "cacheWriteDefault": 0,
      "output": 2300000,
      "webSearch": 10000
    },
    "byBasis": { "apiKey": 36, "planEstimate": 3, "planWithoutEstimate": 3, "unknown": 0 }
  },
  "rate": {
    "windowMinutes": 5,
    "apiEquivalentMicroUsdPerHour": 4200000,
    "realMicroUsdPerHour": 4200000,
    "history": {
      "apiEquivalentMicroUsdPerHour": [0, 1200000, 4200000],
      "realMicroUsdPerHour": [0, 1200000, 4200000]
    }
  },
  "context": {
    "requestId": "req_011CV...",
    "model": "claude-sonnet-4-5-20250929",
    "percent": 2,
    "tokens": 21344,
    "window": { "tokens": 1000000, "source": "record" },
    "estimated": false,
    "uncachedInputTokens": 3,
    "cacheReadTokens": 21054,
    "cacheWrite5mTokens": 0,
    "cacheWrite1hTokens": 0,
    "cacheWriteDefaultTokens": 0,
    "outputTokens": 287,
    "cacheReadPercent": 99,
    "cacheWritePercent": 0,
    "uncachedInputPercent": 0,
    "outputPercent": 1,
    "compactions": [
      {
        "requestId": "req_011CW...",
        "completedAtMs": 1762500000000,
        "beforePercent": 91,
        "afterPercent": 12
      }
    ]
  }
}
```

- `usageSource`: a usage source is attached to the session
  ([SVSB-REQ3](../Session-Viewer-Status-Bar.md#svsb-req3)); `false` means a
  client shows no cost or context chip. `requests` is the number of counted
  requests, and `0` with `usageSource: true` is the `0% ctx` of a session
  before its first main request.
- `context`'s shares (`cacheReadPercent`, `cacheWritePercent`,
  `uncachedInputPercent`, `outputPercent`) are each part's whole percent of
  `tokens`, computed as the TUI computes the `Cached`, `Written`, `Uncached` and
  `Output` rows of its context breakdown (rounded half up, at most 100).
  `cacheWritePercent` covers all three cache lifetimes. Each share rounds alone,
  so the four need not sum to 100.
- `partial`, `estimated` and `unpricedRequests` are the ledger's
  ([LRC-REQ1](../LLM-Request-Capture.md#lrc-req1)): a gap marker, a cut
  stream's estimated usage and requests the price table cannot price, which
  are in no figure.
- `cost.apiEquivalentMicroUsd` and `cost.realMicroUsd` are
  `CostPair::api_equivalent` and `CostPair::real` (the real figure uses the
  API-equivalent cost of a request with no real cost); `realApproximate` is
  `CostFigure::approximate` (the `~` mark), true when
  `requestsWithoutReal` is not 0. `lineage` is present when the conversation
  continues earlier sessions the server holds the cost of. The agent's own
  total (Claude Code's `total_cost_usd`) is a TUI cross-check from the
  agent's status line and is not in this answer. The `by*` rows are the
  popup's breakdowns, each row's `key` the model, role or account.
- `cost.byBasis` counts the requests by the basis of their real cost:
  `apiKey` (served on an API key: the API-equivalent cost), `planEstimate`
  (served on a subscription plan whose account has an estimate for the
  request's model class and mode: the plan cost of
  [Credentials-Management.md § Plan cost](../Credentials-Management.md#mas-plan-cost),
  an estimate, the real figure's `≈`), `planWithoutEstimate` (served on a
  plan without one: no real cost) and `unknown` (the record does not say: no
  real cost). The server prices with the organization's plan-worth listing
  ([Plan worth](#plan-worth)) as it last computed it and never waits for one,
  so a summary computed before the first listing counts those requests as
  `planWithoutEstimate`. A server that predates `planEstimate` omits it; a
  client reads it as 0.
- `rate` is `SessionCost::rate_per_hour` over the default window of 5 minutes
  and `rate_history` in 1-minute buckets, oldest first, both at `asOfMs`; the
  stream pushes the later figures
  ([Session watch streams](#session-watch-streams)).
- `context` is absent before the first measurable main request; its fields are
  `ContextOccupancy` and `compactions` (`compactions` is
  `ah_llm_cost::occupancy::compactions`; a `before` or `after` that does not
  exist is omitted). `window.source` is `record`, `catalog`,
  `one-million-variant` or `default`.
- **Errors** are Problem+JSON ([API Conventions](#api-conventions)): `401`,
  `404` as above, `503` `holder_unreachable` for a local-MITM session whose
  records only its own device's daemon holds when the caller reached the hub.

**As implemented (M12a).** `ah_rest_server::usage_summary` builds the summary and
`handlers::usage_summary` serves both routes.

- The records are the session's history (the store's events and its `events.ahr`) and the
  records the hub holds for the session's remote proxy, pinned to the session's launcher on
  record (or, for a session with no row, to the user they are bound to); a record in both
  sources, or a transcript copy of a proxy record, is counted once by `requestId`. The
  spending rate counts a session from its first request (`session_start_ms` is not given).
- `usageSource` is `true` when the server holds a usage record of the session (or a gap
  marker) or a remote proxy of the organization announced it for the caller, and `false`
  otherwise; the native recorder's attached-before-any-record state is not visible to the
  server.
- `lineage` is omitted: the server holds no cost of the sessions a conversation continues.
  `context.window.source` is `record` when the usage record carries its own context window,
  else `catalog`, `one-million-variant` or `default`.
- A caller the session's row rules admit (a member of the owning team; for a session in a
  personal profile, its owner or an organization operator, per
  [Resource Ownership](../Organizations-and-Teams.md#resource-ownership)) reads
  the same records the session event stream carries to that caller: the launcher's proxy
  records, and none of another user's. The routes widen nothing for a session with a row; for a
  session with no row only the user its records are bound to is admitted.
- A shared view (`?view=shared`, `?st=`) gets `404`, as the usage records do on the session
  event stream.
- The stream follows the session's broadcaster (read-only), its `events.ahr` (checked for
  growth every 250 ms) and the remote proxy's records; it publishes and writes nothing. It
  closes without `end` when everything it followed has ended without the session ending (a
  proxy binding removed for a session with no row), so the client reconnects and is admitted
  afresh.
- `503` `holder_unreachable` is not answered: the hub has no record of which sessions are
  local-MITM, so it serves the records it holds.

##### The usage-summary stream is removed

The `GET /api/v1/sessions/{id}/usage-summary/stream` route is removed (2026-11-19).
Its job is the `detail` level of [Session watch streams](#session-watch-streams),
which the details page uses (the operator's decision 4, 2026-11-17). The one-shot
`GET /api/v1/sessions/{id}/usage-summary` stays. The stream's `summary` and `end`
event names are gone with it.

**Not part of the session event stream, never persisted.** The session event
stream is `GET /api/v1/sessions/{id}/events` (and, multiplexed,
`GET /api/v1/tasks/{id}/events`): the server appends the events it carries,
usage records included, to the session's `events.ahr` through the
`AhrEventWriterRegistry` and replays them from there
([Logs and Events](#logs-and-events)). This stream is a separate response
with its own connection and its own frames. A summary is derived from the
usage records at the moment it is sent; the server never publishes it on the
session's event broadcaster or on the task's event stream, never passes it to
the `AhrEventWriterRegistry` or to any other recording or history store, never
returns it from `GET /api/v1/sessions/{id}/events` or its history routes, and
keeps no backlog of frames. The `llm_usage` records stay the only persisted
source of the figures, so nothing in `events.ahr`, in a session record or in
an export changes because a stream is open.

Frames:

- `event: summary`, `data`: a complete `SessionUsageSummary`, the answer of
  `GET /api/v1/sessions/{id}/usage-summary` at `asOfMs`. Each frame replaces
  the client's whole state; none is a delta.
- `event: end`, `data`: `{"reason": "session_ended"}`, sent once after the
  final `summary` of a session in a terminal status; the server then closes the
  response, and a client that gets it does not reconnect.
- a `: keep-alive` comment every 15 s by default, so a quiet stream (an idle
  session whose rate has fallen to zero) is told from a dead one. The period is
  the server setting `usage-summary.keep-alive-millis`
  ([Configuration.md](../Configuration.md)); the stream tests set it short.

**Connect and reconnect.** The first frame is a `summary` sent at once, whatever
the session is doing. Frames carry no `id`, a `Last-Event-ID` header is
ignored, and a client that reconnects (a dropped connection, a restarted
server) gets that first `summary` again, so it never has to reconcile missed
frames: the latest summary is the whole state.

**When a frame is sent (coalescing).** Per open stream:

- A **change** is a difference, from the last frame sent on that stream, in any
  field the summary carries other than `asOfMs`. The rate and its history
  change with the passing of time as well as with records: a rate is the cost
  of a trailing window divided by the window and falls to zero one window after
  the last response
  ([LRC-REQ2](../LLM-Request-Capture.md#lrc-req2), spending rate), and a
  streaming response raises it while it runs. So the server recomputes the
  summary when a usage record is counted (the one that replaces an estimated
  record included) and, while either rate is not zero, every 2 seconds, and
  sends a frame when it finds a change. Once both rates are zero it stops
  recomputing until the next record; a new empty history bucket alone is not a
  change. An idle session whose rate has reached zero therefore sends nothing
  but the keep-alive.
- At most **one `summary` per 2 seconds** per stream. A change found inside the
  interval is sent when it ends, with the figures of that moment (the latest
  wins; none is queued), so a burst of records is one frame and the last change
  is never lost.
- A frame whose figures all equal the last one sent is not sent.

**Authorization and tenant.** Exactly those of
`GET /api/v1/sessions/{id}/usage-summary`, checked when the stream opens: no
credential is `401`; the session's launcher on record (or, for a session with no
row, the user its records are bound to) reads it, and every other caller, a
caller of another tenant and a session that does not exist get `404`; `503`
`holder_unreachable` as there. The summary is computed per caller and request
and is never shared between streams or tenants.

**The list's compact cost.** A task card or list row shows one cost figure
([WebUI-PRD.md § Where the figures come from](../WebUI-PRD.md#webui-parity-data)),
which comes from the session list and opens no stream: each item of
`GET /api/v1/sessions` ([List Sessions](#list-sessions)) carries a `cost`
field. Between reloads a card's figure changes through the `card` level of its
per-session watch stream ([Session watch streams](#session-watch-streams), approved 2026-11-17).

#### Session watch streams

Approved by the operator on 2026-11-17, with the answers recorded in each part
below. A component of a WebUI page opens a stream for one session at the
monitoring level its own place on the page needs: a card that is on screen asks
for `card`, the details page asks for `detail`, and a session nothing shows has
no stream. Over HTTP/2 these streams are the way cards and the details page
follow their sessions; over HTTP/1.1 the WebUI falls back as described below.

**Route.** `GET /api/v1/sessions/{id}/watch?level=card` or `?level=detail` (SSE,
`text/event-stream`). The level is required; any other value is `400`.

- `card`: the session's `status`, `awaitsInput` and `cost`, the figures of its
  item in [`GET /api/v1/sessions`](#list-sessions). `cost` is `SessionListCost`,
  absent when the caller may not read the usage records or the session has no
  usage source, and then a card shows no chip.
- `detail`: everything `card` carries, and `summary`, the session's
  `SessionUsageSummary`, as the status row's figures.

**Frames.** The first frame is a snapshot; later frames are changes.

- `event: snapshot`, sent at once when the stream opens, whatever the session is
  doing: the complete object at the requested level.
- `event: change`. For `card`, the complete `card` object, sent only when the
  figure the card displays changes: its status, its awaits-input state, or its
  displayed cost figure (the figure the Show real cost choice selects, with its
  `~` mark). A record that changes no displayed figure sends nothing. For
  `detail`, the `summary`'s top-level fields that changed (`asOfMs` always), each
  replacing the client's field whole, as the `detail` level defines a change.
- `data` is a JSON object: `{"sessionId": "...", "level": "card" | "detail", ...}`
  with the fields above. Frames carry no `id`, `Last-Event-ID` is ignored, and a
  reconnect starts with a new snapshot, so a client never reconciles missed
  frames.
- A `: keep-alive` comment every 15 s by default (`watch.keep-alive-millis`,
  [Configuration.md](../Configuration.md)).

**Not part of the session event stream, never persisted.** The server derives
each frame from the session's current state when it sends it. It never publishes
a frame on the session's event broadcaster, never passes one to the
`AhrEventWriterRegistry`, never writes one to `events.ahr`, a session record or
an export, and keeps no backlog. The task-level event stream
(`GET /api/v1/tasks/{id}/events`) is unchanged by this section.

**Authorization and tenant.** Exactly those of
`GET /api/v1/sessions/{id}/usage-summary`, checked when the stream opens: no
credential is `401`; a caller who may not read the session and a session that
does not exist both get `404`, so a caller cannot tell them apart; `503`
`holder_unreachable` as there. A frame is computed per caller and stream and is
never shared between streams or tenants. No `cost` is sent for a session the
caller may not read.

**Coalescing.** Per stream, as the `detail` level: at most one `change`
per 2 s. A change inside the interval is sent when it ends, with the figures of
that moment; the latest wins and none is queued. A `card` is recomputed when the
session's status or `awaitsInput` changes and when a usage record is counted; a
`detail` follows the usage-summary rules.

**The usage-summary alias is removed.** `GET /api/v1/sessions/{id}/usage-summary/stream`
and its `event: summary` and `event: end` frames no longer exist; the details page
uses `GET /api/v1/sessions/{id}/watch?level=detail`, whose frames are the
`snapshot` and `change` frames above.

**Deployment: TLS and HTTP/2.** A stream is one HTTP response, so over HTTP/1.1 a
browser's six-connections-per-origin limit caps how many a page can hold. Over
HTTP/2 each stream is one of up to 128 concurrent streams on a connection
(nginx's default).

- The WebUI is supported over TLS with HTTP/2 only. The fleet hub is reached
through [`ah-load-balancer`](../../nix/nixos-modules/ah-load-balancer.nix),
which serves `listen 443 ssl http2` and proxies each request to the hub over
HTTP/1.1 with `proxy_http_version 1.1` and `proxy_buffering off`.
<!-- cspell:ignore Referer (the HTTP header's own spelling) -->

- `ah-load-balancer`'s access log records time, method, the path without its
  query string (`$uri`), status, sizes and duration, and no referrer: a share
  token travels in the query string (`?st=`), and nginx's default `combined`
  format would write the request line with it, and the `Referer` of the next
  page, to disk. Its error log is held to the same rule as the breakage-ingest
  origin's ([Breakage-Ingestion-API.md § Deployment](../Breakage-Ingestion-API.md#deployment)).
- The fleet hub's TLS front is an nginx with HTTP/2 enabled and a certificate
  for the hub's host name from the organisation's dev root CA. The WebUI is
  served at `https://<hub host>`, and port 39030 stays open for executors.
  M12a's tests do not wait for that deploy: they run on their own fixtures.
- A plain `listen 80` deployment and direct access to the hub stay on HTTP/1.1,
  and the WebUI uses the fallback there.

**Fallback over HTTP/1.1.** The client learns the protocol from the session list
request: the `nextHopProtocol` of its Resource Timing entry for `GET /api/v1/sessions`
(`h2` or `http/1.1`), a same-origin request the page makes before any card renders.
An empty value, which a cross-origin response without `Timing-Allow-Origin` gives, is
HTTP/1.1. Until that entry exists the page assumes HTTP/1.1, and no card opens a stream.
_Manager's correction, 2026-11-19 (approved detail): the first watch response's entry
was the source before. A browser creates a Resource Timing entry only when a response
completes, and a live watch stream never completes, so the decision could not be
reached and every page fell back. The operator's decision (per-session HTTP/2 streams
with the HTTP/1.1 fallback) is unchanged; only the source of the protocol moved. No probe
request and no protocol field are needed._

- Over HTTP/2 the component opens its streams as described above.
- Over HTTP/1.1 the behaviour is today's: the dashboard keeps four live slots for
  per-session event streams, the cards without a slot show status and
  awaits-input from the session list refreshed every 30 seconds
  (WDASH-REQ1, WebUI-PRD.md), and the details page keeps its usage-summary
  stream. The card chip's figure comes from the list's `cost` field at that
  30-second refresh.

**Limits and server cost.** Each open stream is one subscription in the hub,
which reads the session's ledger and status when a change is due and holds the
last frame it sent. Through nginx each stream holds one client connection (an
HTTP/2 stream) and one upstream HTTP/1.1 connection for its life; the
`keepalive 32` upstream pool is idle, not a cap. nginx's `worker_connections 4096`
bounds the sockets of each worker, two per stream.

- At most **64** open streams per credential, and **8** per session. Above either,
  `429` with `Retry-After`.
- The client caps its own streams at **64** per page, the same as the credential
  limit, below the 128 an HTTP/2 connection allows.
- nginx's per-address cap (`limit_conn`, which counts each HTTP/2 request) is only
  a pre-authentication abuse guard, never the tenant boundary: many principals
  can share one address behind a NAT or a corporate egress. It is configurable in
  `ah-load-balancer` (`rateLimit.connectionsPerAddress`) and defaults to **256**,
  four times the per-credential budget, so one page's streams and a few
  principals behind one address stay below it. Isolation between principals is
  the per-credential and per-session budgets above.

**Head-of-line blocking.** HTTP/2 flow control is per stream: a slow reader of one
stream does not stop the others at the HTTP level. TCP is not per stream, so
packet loss on the one connection still delays every stream on it. Each stream
has its own upstream connection, so the nginx-to-hub leg has no shared queue.
Whether a slow client stalls its other streams in nginx's writes is measured in
the deployment test.

**HTTP/3 over QUIC.** A later step for the same loss case. The front has no QUIC
listener, and nothing here depends on it.

#### Update Session

- `PATCH /api/v1/sessions/{id}` with `UpdateSessionRequest` → the updated session (`200`, the same shape as `GET /api/v1/sessions/{id}`). `PUT` on the same path is accepted as an alias.

  The fields a client may change. Today that is only `priority`
  ([Inbox-Prioritization.md](../Inbox-Prioritization.md#session-priority)):

  ```json
  { "priority": "high" }
  ```

  A change is recorded on the session's timeline as a `priority_changed` event and
  broadcast over the session's SSE stream, so every open view re-sorts:

  ```json
  {
    "type": "priority_changed",
    "from": "normal",
    "to": "high",
    "by": "user",
    "timestamp": 1760000000000
  }
  ```

  `by` is the authenticated user id when the request carried one, otherwise
  `user`. Setting the level the session already has changes nothing and records
  nothing.

  Errors: `400` for an unknown level (`"critical"`), an unknown field or a body
  that names no field — the session is left untouched and no event is recorded;
  `404` for a session this tenant cannot see; `409` for a session that has no
  session record to keep a level on (a direct local launch reconstructed from its
  recording).

  Every session object — in `GET /api/v1/sessions`, `GET /api/v1/sessions/{id}`
  and task responses — carries `priority` (`urgent`, `high`, `normal` or `low`;
  `normal` for a session created without one). `CreateTaskRequest.priority` sets
  it at creation; a request without one starts at its `parentSessionId`'s level,
  or at `normal`. A branch (`POST /api/v1/sessions/{id}/branch`) and an SDK
  sub-session start at their parent's level and are independent afterwards.

#### Task-level Pause / Resume / Stop

- `POST /api/v1/tasks/{id}/pause`
- `POST /api/v1/tasks/{id}/resume`
- `POST /api/v1/tasks/{id}/stop` (graceful) and `DELETE /api/v1/tasks/{id}` (immediate cancel)

Task-level lifecycle control fans out to every active session belonging to the task. The server iterates `GET /api/v1/tasks/{id}/sessions`, filters to sessions whose status is actionable, and calls the corresponding per-session endpoint on each one:

- `POST /api/v1/tasks/{id}/pause` → `POST /api/v1/sessions/{sessionId}/pause` for every running/queued/provisioning/resuming session.
- `POST /api/v1/tasks/{id}/resume` → `POST /api/v1/sessions/{sessionId}/resume` for every paused/pausing session.
- `POST /api/v1/tasks/{id}/stop` → `POST /api/v1/sessions/{sessionId}/stop` (graceful) for every active session.
- `DELETE /api/v1/tasks/{id}` → `DELETE /api/v1/sessions/{sessionId}` (immediate cancel) for every active session.

A stop or cancel is honoured at every point of a session's launch, not only once its agent runs. A session stopped or cancelled while `queued` is never claimed; one stopped or cancelled after the executor claimed it — while it is `provisioning`, or once it reads `running` but before its agent process is started — ends `stopped` or `cancelled`, its provisioned workspace is released, and its agent is never started. A stop or cancel that arrives while the executor is spawning the agent waits for the spawn and then stops the started agent. The spawn and the registration of the started agent do not depend on the task or request that began the launch: when that is abandoned after the agent started (a shutdown, a timeout, an aborted task), the agent is still registered, so a later stop or cancel finds it and returns only after the agent's process tree is retired.

The release of a provisioned workspace does not depend on the memory of the executor that provisioned it. The executor records the workspace's cleanup token on the session record, in the same write that records the workspace's mount path and before the agent starts (a hand-over to a continuation moves it; a successful release clears it), so a stop or cancel that reaches the server after it restarted still releases the workspace. On start the executor reconciles the records: it finishes the release of every session already `stopped` or `cancelled` whose record still holds a token — a release the restart interrupted — and keeps every other session's token, so a `completed` or `failed` session keeps its workspace across a restart, as it does without one, until a stop or cancel.

Stopping or cancelling a running session ends every process of its launch, the agent included, whether or not the agent is responsive. An ACP agent leads a process group of its own (its ACP client starts it so, because agent wrappers reparent their payloads), which the signals that end its launch do not reach: the executor's retirement of the launch's process group, the recorder's termination of its terminal's process group and the terminal's hang-up all stop at the ACP client. So an ACP client told to terminate (`SIGTERM`, `SIGHUP` or `SIGINT`) first retires its agent's process group, `SIGTERM` to the group, up to one second for the agent to exit and then `SIGKILL` to the group, and only then exits by that signal. An agent that is busy in a tool call or a streaming response, never reads its closed input, or ignores `SIGTERM`, therefore stops with its session. A process that leaves the agent's group (`setsid`, `setpgid`) is outside this guarantee. On Windows the launch runs in a Job object, which the agent inherits, and retiring the launch retires the Job. An ACP server (the access point) is not an ACP client in this sense; it retires the adapter processes it pools by this escalation, preceded by the closing of the adapter's input and a grace for it, on its own stops, when an adapter goes idle and when it is killed, as [ACP.md § Adapter Process Lifetime](../ACP.md#adapter-process-lifetime) specifies.

Request body (pause):

```json
{ "reason": "user requested pause" }
```

Request body (resume):

```json
{ "message": "continue from current state" }
```

`reason` and `message` are optional context strings; when provided the server forwards them to each per-session call as the analogous field.

Response `200 OK`:

```json
{
  "id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "status": "paused",
  "affectedSessions": [
    { "id": "01HVZ6K9T1...impl", "status": "paused" },
    { "id": "01HVZ6K9T1...rev1", "status": "paused" }
  ],
  "skippedSessions": [
    {
      "id": "01HVZ6K9T1...sup",
      "status": "completed",
      "reason": "session already in terminal state"
    }
  ]
}
```

- `status` summarizes the task's aggregate state after fan-out (`paused` when every still-actionable session was successfully paused; `partial` if at least one per-session call failed; `unchanged` if no sessions were eligible to act on).
- `affectedSessions`: sessions on which the per-session call succeeded. In the answer of a pause, a session the daemon launched or adopted also carries `pauseMechanism`, the mechanism that paused it and that its recorded paused state names, one of the containment controller's mechanism names: `cgroup-freeze` (its session cgroup was frozen), `signal-stop` (its process tree was stopped with signals) or `job-suspend` (every process of its Job Object was suspended) ([Agent Session Supervision §4](../Agent-Session-Supervision.md), "Pausing and resuming a daemon-launched session"; _amendment of 2026-12-08, approved by the manager on the operator's decision of 2026-12-08, checked against the diff_).
- `skippedSessions`: sessions that were skipped (already in a terminal state, or rejected the call); each entry includes the current `status` and a short `reason`.

Idempotency: pausing an already-paused task or stopping an already-stopped one returns `200 OK` with `status: "unchanged"` and the appropriate skipped list — never `4xx`.

Response `404 Not Found` when the task does not exist. Response `502 Bad Gateway` when the per-session fan-out encountered transport errors for at least one session; the body still includes the partial result. Response `409 Conflict` (_amendment of 2026-12-08, approved by the operator on 2026-12-08_) when no session was affected and every per-session failure is a refusal that changed nothing: a pause or resume of a session the daemon launched or adopted that no mechanism can pause or resume ([Agent Session Supervision §4](../Agent-Session-Supervision.md), "Pausing and resuming a daemon-launched session"; _wording amended 2026-12-08, approved by the manager on the operator's decision of 2026-12-08, checked against the diff: a session without a session cgroup is now paused by stopping its process tree, not refused_). Each refused session is listed in `failedSessions` with its unchanged `status` and an `error` that says the session cannot be paused (or resumed) and why; the body has the same shape as for `502`.

#### Close a Task

- `POST /api/v1/tasks/{id}/close`

Records the terminal status a task reached. Unlike pause/resume/stop/cancel above, this does **not** fan out over sessions — it writes the task's own status, and is the only way a task with no sessions can become terminal.

That case is not hypothetical: `ah exec` opens a task per workflow run and the run names no agent, so it has no session for `stop`/`DELETE` to act on and both would report `unchanged` forever. Ending the task is what revokes every task-scoped SDK token minted for it (see [Task-Orchestration-SDK.md](../Task-Orchestration-SDK.md) — "expires when the task reaches a terminal status"); a token's own JWT expiry is thirty days out, so a run that never closes its task leaves a live manager-scoped credential behind for a month.

Request:

```json
{ "status": "completed" }
```

`status` must be `completed`, `failed` or `cancelled`; any other value is `400 Bad Request` rather than a silent no-op, because the caller's whole purpose is to end the task. `cancelled` means an operator called the work off; a process reporting its own outcome uses `completed` or `failed`.

Response `200 OK`:

```json
{
  "id": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
  "status": "completed",
  "changed": true
}
```

Idempotent: a task that is already terminal keeps the status it reached and reports `changed: false`, so a retry after a dropped response cannot rewrite a `failed` run as `completed`. Response `404 Not Found` when the task does not exist or belongs to another tenant.

**Authorization.** Normal REST authentication, and deliberately **not** part of the SDK allowlist: a task-scoped SDK token must not be able to terminate its own task, or a prompt-injected loop could revoke its supervisor's credential and abandon the work while the run still reported success.

#### Cache Warmth

Every session object in `GET /api/v1/sessions` and `GET /api/v1/sessions/{id}`
carries `cacheWarmth` once the server has observed anything to estimate it from
(a captured LLM request or an agent activity event): its prompt-cache warmth
estimate ([Inbox-Prioritization.md](../Inbox-Prioritization.md#cache-warmth)). A
list item omits it as well while the server is still reading the session's
history to estimate it: the list does not wait for that read, and a later read
or the session's `cache_warmth` frame (below) brings the estimate
([Inbox-Prioritization.md § Where it lives](../Inbox-Prioritization.md#where-it-lives),
`[status:proposed]`).

```json
"cacheWarmth": {
  "state": "warm",
  "deadline": "2026-10-24T09:05:00Z",
  "confidence": "exact",
  "surface": "claude-code-short",
  "ttlSecs": 300,
  "anchor": "2026-10-24T09:00:00Z",
  "prefixTokens": 30032,
  "source": "capture"
}
```

`state` is `warm`, `expiring`, `cold`, `neutral` or `unknown`; `confidence` is
`exact`, `estimated` or `learned`; `source` is `agent`, `provider`, `capture`,
`learned` or `activity`. `deadline`, `surface`, `ttlSecs`, `anchor`,
`prefixTokens` and `source` are omitted when not known. The estimate's stake is
internal and is never part of the response. Clients count down from `deadline`
themselves.

When the estimate's state or deadline changes, including the timed transitions
to `expiring` and `cold`, the session's SSE stream
(`GET /api/v1/sessions/{id}/events`) carries a frame of event type
`cache_warmth`:

```text
event: cache_warmth
data: {"sessionId":"01HVZ6K9T1N8S6M3V3Q3F0X5B7","cacheWarmth":{"state":"cold","deadline":"2026-10-24T09:05:00Z",...}}
```

The frame has no `id`: the estimate is derived state, not a timeline event, so
it is not replayed after a reconnect (read the session for the current one), and
a client that decodes only `session` frames skips it.

#### Inbox

- `GET /api/v1/inbox`

Every item waiting for the operator, in the next-item selector's order
([Inbox-Prioritization.md](../Inbox-Prioritization.md#next-item-selector)), so
the WebUI, the TUI and the CLI render one order instead of computing their own.
The sessions are scoped as on `GET /api/v1/sessions`, including its `org_id`
and `project_id` query filters. ☐ An `async_feedback` item whose request names
no session (q6, operator 2026-12-04) has no `session`; it carries `taskId` and
the task's title instead (✓ (ah-manager-questions q8, built with the item; _Approved 2026-12-11 by ZK (q8: async feedback inbox listing)._): the fields are
`taskId` and `taskTitle`, and an item with a session carries neither), its id is
`feedback:<requestId>`, and its task is
scoped as on `GET /api/v1/tasks`
([Inbox-Prioritization.md → How the server serves it](../Inbox-Prioritization.md#how-the-server-serves-it)).
_Approved 2026-12-10 by ZK (ah-manager-questions q6: sessionless inbox requests)._

```json
{
  "items": [
    {
      "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7@1793826000000",
      "kind": "ended_turn",
      "session": {
        "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "title": "Rework the vault unsealing",
        "host": "nixos-ci-bare-002",
        "agent": "Claude",
        "status": "running",
        "label": "Rework the vault unsealing (nixos-ci-bare-002)"
      },
      "priority": "normal",
      "effectivePriority": "high",
      "boost": {
        "reason": "recent",
        "reasons": ["cache_warm", "recent"],
        "deadline": "2026-11-04T21:10:00Z"
      },
      "position": 1,
      "explanation": "Normal priority, raised · cache warm, 4:40 left · stopped just now",
      "enteredAt": "2026-11-04T21:00:00Z",
      "cacheWarmth": { "state": "warm", "deadline": "2026-11-04T21:04:40Z", "...": "..." }
    }
  ],
  "generatedAt": "2026-11-04T21:00:15Z",
  "nextChangeAt": "2026-11-04T21:03:40Z"
}
```

- `kind` is `blocked_question`, `ended_turn`, `permission_gate`,
  `login_request`, `login_expired`, `approval_request`, `async_feedback`,
  `budget_approval_required`, `security_approval`, `areq_approval`,
  `interactive_command`, `call_verdict` or `unreviewed_note`. A blocked question carries its text as
  `question`; an approval request its step's summary.
- ☐ `tags` (AFB-REQ8, approved 2026-12-26): the tags of the feedback request
  behind the item, on an `async_feedback` item and on a `blocked_question` whose
  `requestId` names a feedback request; omitted when empty. The item's
  originating session is its `session` (`id`, `title`, `handle`, `label`), or
  `taskId` and `taskTitle` on an item no session raised. A tag change wakes the
  inbox stream (`rank`).
- ☐ Search (WINBOX-REQ4, approved 2026-12-26): `?q=<query>` keeps only the
  items matching the inbox search grammar
  ([Inbox-Prioritization.md § Searching the inbox](../Inbox-Prioritization.md#searching-the-inbox));
  `?tag=<tag>` adds the term `tag:<tag>` and `?session=<name>` the term
  `session:<name>` to it, so `?tag=bios&session=fix-parser` keeps the items
  tagged `bios` of a session named like `fix-parser`. Like `live_blocking`, a
  search removes items and moves none: the matches keep the selector's order and
  their `position` in the whole inbox. A daemon applies it after merging its
  fleet's items, so a connected server's items are searched by the tags they
  carry. A cursor read (`?cursor=`) with a search reports the cursor's place
  among the matches, and `POST /api/v1/inbox/cursors/{name}/next` and `…/prev`
  take the same `q`, `tag` and `session` and move through the matches only
  ([Inbox cursors](#inbox-cursors-fes-m0-for-fes-m13)).
- A `login_expired` item (the agent's own login expired and ended its turn,
  [Session-Activity-States.md § An expired login](../Session-Activity-States.md#an-expired-login))
  carries `rotation`: `outcome` (`rotating` while credential rotation runs;
  `login_requested` once it could not switch the session and raised a login
  request to renew the login, named by `loginRequestId`; `needs_operator`
  when it could do neither), `reason` (the account switch's refusal code:
  `holder_unreachable`, `no_alternate`, `pinned`, `target_not_permitted`,
  `holder_timeout`, …) and `actions` (`send_login`). A rotation that
  switched the account, or whose login request was completed, resumes the
  session, whose item then leaves the inbox. `send_login` is the prompt
  `/login`, sent with
  [`POST /api/v1/sessions/{id}/prompt`](#send-prompt-to-existing-session).
- ☐ Proposed (2026-12-03;
  [Inbox-Prioritization.md § Inbox Items](../Inbox-Prioritization.md#inbox-items)):
  three more kinds, each with its own block. The kinds and their blocks are
  in the contract (`InboxItemKind`, `InboxItem.security`, `.areq`,
  `.command`). A server lists a `security_approval` item for each sudo or
  egress request parked for a person on a session the caller's inbox scopes
  in, since the request was parked, beside the session's own wait:
  - a request a launcher's broker parked, which reaches every server that
    holds the session's timeline as an `approval_required` event of
    `category` `sudo` or `egress` (`request` `sudo:<id>` or `egress:<id>`,
    `summary` the command, or the domain and port) and leaves at its
    `session_activity_observation` named `ah.gate.decided`, or when the
    launcher's execution ends (the session stops, is interrupted or ends, or
    a later execution starts)
    ([Sandboxing/Sudo-Broker.md § Approval transport](../Sandboxing/Sudo-Broker.md#approval-transport));
  - a request a broker in the server's own process parked on its sudo or
    domain approval bridge (the requests `GET /sessions/{id}/sudo-approvals`
    and `…/domain-approvals` list), which leaves when it is decided or times
    out.

  A park and a decision wake the inbox stream.
  A server lists `areq_approval` items too: one for each requirement in its
  ledger's `proposed` stage, on the Manager session behind it (the session
  that answered the proposal's conversation last, its `currentSessionId`,
  else the first session the ledger tracks for it) when the caller's inbox
  scopes that session in; a proposal with neither is not listed. It is
  `normal`, `high` when that session is high or urgent, entered when the
  requirement became proposed, and leaves when it is approved, rejected or
  withdrawn. The ledger is read as it last computed; a computation that
  changes which requirements await approval (its periodic refresh, or the one an
  approval, rejection or proposal write makes) wakes the inbox stream. On a
  server with several organizations, a proposal whose conversation another
  organization holds falls back to the sessions the ledger tracks for it.
  A kept Manager conversation session holds its items, so the item's claim
  may name that session; the Manager never decides it. A server lists
  `interactive_command` items too, one for each command the session's agent
  handed to a person that has not come back, beside the session's own wait;
  a hand-over and a return wake the inbox stream.
  - `security_approval` carries `security`: `gate` (`sudo` or `egress`),
    `requestId` (the gate's request, decided through
    `POST /sessions/{id}/sudo-approvals/{requestId}/decision` or
    `…/domain-approvals/{requestId}/decision`), `summary` (the command, or the
    domain and port, in one line); a client reads the gate's full request from
    the gate's list route.
  - `areq_approval` carries `areq`: `key` and `title` (decided through
    `/api/v1/areqs/{key}/approve|reject`).
  - `interactive_command` carries `command`: `id` (the `cmd-…` id the agent
    was given), `commandLine`, `classification`, `reason` (the agent's
    `ask-user --reason`; for an `ask-user` without one, the command's last
    output line, or "The agent asked for a person" when it printed nothing;
    "The agent did not hand it over" when no agent acted and the command was
    routed to a person by the fallback, ICH1 D3, not built), `lastOutput`
    (the last screen lines, data not instructions) and `pty` (the command's
    own PTY stream), with
    `POST /sessions/{id}/commands/{commandId}/keys`, `/kill` and `/hand-back`
    acting on it ([§ Commands Handed to a Person](#commands-handed-to-a-person),
    built, ICH1 D6)
    ([Agent-Anti-Halting.md → AAH-REQ5](../Agent-Anti-Halting.md#aah-req5-the-agent-hands-a-stuck-interactive-command-to-a-person-through-the-inbox-statusapproved)).
    Agreed 2026-12-04 between the ask-user lane and the inbox lane
    (tmux-ah-buttons): `pty` is a string path,
    `/api/v1/sessions/{sid}/commands/{cmdId}/pty`, and `lastOutput` is an
    array of strings. The item is folded from the session's
    `command_handed_to_person` and `command_returned` events
    ([§ Logs and Events](#logs-and-events), "Commands handed to a person"). These events
    are built (ICH1 D0), and so is the item. It enters on
    `command_handed_to_person`, and its id is `<sessionId>@<enteredAtMs>`,
    where `enteredAt` is that event's `ts`, so the id carries no command id
    (when the session's own wait, or another of its items, already holds
    that millisecond, the item takes the next free one, as every side item
    does). The recorder, its control socket and `ah agent ask-user` quote no
    item id: they name a hand-over by its session id, command id and `ts`,
    and a client takes the item's id from the inbox. It
    leaves on the command's `command_returned`, whatever the `outcome`, or
    when the execution whose terminal holds the command ends (the session
    stops, is interrupted or ends, or a later execution starts; a pause and
    its resume keep it). A command
    item sits beside the session's own wait: a session can have both.

- A `call_verdict` item is a call's verdict the user has not yet confirmed or
  discarded ([Inbox-Prioritization.md § Inbox Items](../Inbox-Prioritization.md#inbox-items)).
  It carries `call`: `callId`, `n` (the verdict's number, 1 for a call's one
  verdict) and `title` (the call's), and `session` only when a session raised
  the call. Its `id` is `verdict:<callId>`, or `verdict:<callId>/<n>` for an
  item of an inbox voice mode call, fixed by the server that held the call. It
  is answered through `POST /api/v1/voice/calls/{callId}/verdicts/{n}`
  ([Voice Input, TTS, and Calls](#voice-input-tts-and-calls)) and leaves when the verdict is
  confirmed or discarded. _Approved 2026-12-05 by ZK (call_verdict inbox kind)._

- _Approved 2026-12-07 by ZK (mobile-pwa, unreviewed_note inbox item)._ An `unreviewed_note` item is
  one rough note of the caller's not yet reviewed
  ([Inbox-Prioritization.md § Inbox Items](../Inbox-Prioritization.md#inbox-items)). A server
  lists one for each note `GET /api/v1/voice/notes?status=unreviewed` returns to the caller.
  - Its `id` is `note:<note id>`; its `priority` is the one the hub's
    `[voice.notes] inbox_priority` gave it when the note was stored (default `low`); its
    `enteredAt` is the note's capture time.
  - It carries `note`: `id`, `capturedAt`, `surface` and `excerpt` (the start of the
    redacted transcript, at most 120 characters, or `null` when transcription failed).
  - It has no `session`. Its id has no `@`, so no session is read from it: `claim`, its
    release and `stop-manager` answer `404 Not Found` for it, and the evaluation scheduler
    skips it.
  - It has no answer route: the client opens `/notes?note=<note id>` on the hub that holds
    it (on a daemon's merged inbox, under the item's `serverOrigin`). It leaves when the note
    is reviewed or deleted.
  - It is listed to the user who captured the note, on a read with no filter or with that
    user's `org_id`, and to a daemon whose fleet credential for the hub is that user's. A read with a
    `project_id` filter, or scoped to a team, does not list it.
  - A note stored, reviewed or deleted wakes `GET /api/v1/inbox/events`, whose `changed`
    frame names the item in `entered` or `left`.

- `session` is optional
  (_Approved 2026-12-07 by ZK (mobile-pwa, unreviewed_note inbox item)._): it is absent on
  an `unreviewed_note` item and on a
  `call_verdict` that no session raised, and every client shows an item
  without one, naming it by its `explanation`.
- _Approved 2026-12-10 by ZK (mobile-pwa: serverOrigin, caller-own notes, notes as drafts)._ Fleet note links
  ([Inbox-Prioritization.md → A fleet's inbox through the local daemon](../Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon)):
  `server` and `serverOrigin` are present only on a daemon's merged inbox, on an item from
  a connected server. `server` is the `[servers.<name>]` name. `serverOrigin` is that
  catalog entry's `url`, the base URL as `GET /api/v1/fleet/servers` lists it: scheme,
  host, port and any path prefix (a hub behind a reverse proxy at `https://h/ah` keeps
  `/ah`), with no userinfo, query, fragment or trailing `/`. It is a base URL, not a strict
  origin. A client opens an item without a `session` under it: an `unreviewed_note` at
  `<serverOrigin>/notes?note=<note id>`. An item of the daemon's own has neither field.
  The URL is the one the daemon reaches the hub at. The client's browser may not reach
  it (a tunnel, a forwarded port, a LAN-only name) and holds no session there, since
  the daemon holds the fleet credential. The client opens the link as it is, and the
  hub's WebUI asks the user to sign in when it needs to. The field only finds the note:
  the hub still decides who reaches it.
- `session.label`, when the item has a `session`, is how every client names the session: its `title` (the
  description, else the first line of the prompt, never a placeholder such as
  "Unknown task") with the `host`, or, when the server knows no title, the
  agent, the host and the first segment of the id
  (`Claude Code on gpu-server-001 · 420a67fa`). How long the item has waited
  is its `explanation`.
- `id` is the session and the start of its wait: it stays the same while the
  item waits and differs for the session's next wait. An item without a
  `session` has an id with no `@` (`verdict:…`, `note:…`).
- `boost` is present only while the item is boosted. `reasons` lists every
  reason that applies (`cache_warm`, `recent`). `deadline` is when the boost
  ends, the later end when both apply, and `reason` is the reason it belongs
  to. A cache boost on local inference has no deadline.
- `enteredAt` is when the agent stopped, or when the feedback was requested;
  on an `unreviewed_note` item, the note's capture time.
- _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ `requestId` (the feedback
  request the agent parked under, which an answer to the item resolves; not an
  LLM request id), `manager` (the session's `manager` block, with `workspaceMandate` as
  `GET /api/v1/sessions/{id}` serves it) and
  `managerRole` (the `ah.manager.role` label of a Manager's own session), each
  present when the session has one. _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._
  `manager` is optional and may be absent although the session
  has a block: a polled read does not read the sessions for it (HHP-M3). A
  scheduler that evaluates the item reads the block from the session itself
  (`manager` on [`GET /api/v1/sessions/{id}`](#get-session)). A Manager's scheduler on another server
  reads them
  ([Inbox-Prioritization.md → A fleet's inbox through the local daemon](../Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon)).
  As implemented (2026-12-05), an item carries the `requestId` of every wait
  that names one: a question's or permission gate's, a turn end's, a login
  request's (its `login_required` request) and an approval request's (its
  `approval_required` request); a `security_approval` carries its gate's id.
  A wait's request is the latest one of a park at least as specific as the
  wait (a question while a login is pending leaves the login's). A wait the
  server stored before this shows its request from its session's next park.
- `managerDisposition` (approved 2026-11-27 by ZK (ah-manager-questions q2)): what the Manager did with the item, present once
  a Manager acted on it. Its fields are `kind` (`answered`, `reframed`,
  `passed_on` or `proposed`), `at`, `forkSessionId`, `reason`, `specRefs`,
  `sources`, `manager` and, for `reframed`, `reframedRequestId`. `manager`
  names the Manager by the name it had when it acted (_Approved 2026-12-28
  (routine Design, under the operator's rulings of 2026-12-21 and
  2026-12-27): the field and the name it holds._), and `forkSessionId` links to the Manager session that
  acted, present only when the server knows it
  (_Approved 2026-12-27 by ZK (record of a Manager act)._ "The Manager's name,
  plus a link to its session when known";
  [Manager-Agent.md → The record of a Manager act](../Manager-Agent.md#the-record-of-a-manager-act))
  ([Manager-Agent.md → FM-REQ55](../Manager-Agent.md#fm-req55-the-manager-answers-reframes-or-passes-on-a-sub-agents-question-as-the-answering-modes-allow)).
  An item the Manager owns is not listed; its reframed question is, with
  `reframes` naming it. The field is the contract's `InboxManagerDisposition`.
  The server's evaluation scheduler fills it from its record of the item
  when an evaluation on this server answers the item (a delivered answer or
  product decision: `answered`), reframes it (`reframed`, naming the
  request whose `reframes` names the item, and the Manager session that
  raised it) or passes it on (`passed_on`). A `continue`, and a decision
  the consent rule or the held rule did not carry out, records none.
  The record goes with the item: a session's next wait is a new item, with
  none.
- `enhancement` (_Approved 2026-12-18 by ZK (manager ask and the Secretary)._ When it is present:
  _Approved 2026-12-20 by ZK (q-20261220T221920-51d647)_;
  [Manager-Agent.md → Enhancing a question before it is presented](../Manager-Agent.md#enhancing-a-question-before-it-is-presented)):
  the Manager's enhancement of the question, present once a Manager fork started to
  enhance it before presenting it, with the fields `state` (`studying`, `refining` or
  `ready`), `bundle` (a `DecisionBundle` or `null`), `forkSessionId`, `rounds`,
  `holdUntil`, `since` and `updatedAt`. `studying` is set when the fork starts the
  enhancement, `refining` and `ready` by the bundle's verdict, and `rounds` counts the
  `refine` verdicts. An item the Manager answers without presenting it has no record. An
  item whose notification is held while the Manager prepares it is listed all the same;
  `holdUntil` is when the hold ends at the latest (by the item's `effectivePriority` and
  `manager.notification-hold`), recomputed when that priority changes, and `null` once
  the notification is sent or for an item that is not held. While `state` is `studying`
  or `refining`, a client shows the "Manager preparing" indicator and labels `bundle`
  partial (_Approved 2026-12-17 by ZK (manager ask and the Secretary)._ for the
  indicator, the partial bundle and the urgency-scaled hold; the indicator's label:
  _Approved 2026-12-18 by ZK (manager ask and the Secretary)._). The record goes with the item, as `managerDisposition` does.
- `lastMessage` (2026-12-04, the inbox page's ended-turn card in
  WebUI-PRD.md; filled since 2026-12-05): on an `ended_turn` item, the
  agent's last message of the turn (its thinking left out), kept to 2000
  characters, then `…` where it was cut. User input or a resume starts a new
  turn, so a turn with no message of its own has none; a message recorded
  just after the turn's end still counts. A wait the server stored before has
  it from its session's next turn end. For an ACP agent the message is the
  last thought chunk the bridge received (`AgentThoughtChunk`), which may be
  reasoning rather than what it said.
- `cacheWarmth` is the session's estimate as on the session list; the stake
  that ranks the items is never part of the response.
- ☐ `familiar` and `executiveSummary` (FM9, 2026-12-21): whether the caller
  still remembers the item's session
  ([Inbox-Prioritization.md → The Operator's Memory of a Session](../Inbox-Prioritization.md#the-operators-memory-of-a-session)).
  `familiar` is `true` when the caller's last interaction with the session
  is within `inbox.familiarity-window` of the server clock's now, and `false`
  otherwise, including a session the caller never interacted with. It is
  present on every item of a session this server holds, and absent on an
  item with no session and on a server that predates it; a merged fleet
  item carries its owning server's value. `executiveSummary` is
  `{"text", "updatedAt"}`, present only on an item whose `familiar` is
  `false` and whose session has a summary: its task's plan
  `:executive_summary:` as the loop driver last wrote it to
  `.ah/loop-state/loop-state.json`, with the time that file was written
  (`updatedAt` is absent when the filesystem reports none). A hosted server,
  which does not read task workspaces, sends no summary.
  The session's stored summary
  ([CLI/session.md → ah session status](../CLI/session.md#ah-session-status))
  takes its place for a session without a plan once that record exists. A
  familiar item carries no summary. The caller is the user the request
  authenticates as, or the operator of a single-user server who names none,
  as for the inbox cursors. The server records a last interaction for
  (caller, session) at each of:
  - a message or answer the user sends to the session (the routes the
    Manager consent guard wraps as the user's send: a prompt, terminal
    input, an inbox answer or approval, a feedback response), once the
    session got it, or the machine that runs a direct session was handed it
    (`202 relayed`): a send that fails or is refused (`accepted: false`)
    records nothing;
  - a viewing heartbeat with `?attach=true` (§ Viewing heartbeat): a
    terminal attached to the session;
  - a viewing heartbeat that continues a run of heartbeats for the session,
    each within 60 s of the one before, that began at least
    `inbox.familiarity-dwell` earlier: the session's page in the foreground
    that long.

  A Manager's or an agent's credential records nothing at any of them.

  The facts are kept in the server's memory: a restart forgets them, and
  every session is unfamiliar until its next interaction, which errs toward
  showing the summary.

- `managerComposing`: a Manager is composing an answer for the item now
  (_Approved 2026-11-26 by ZK (B35)._ The user sees
  that the Manager is composing, and it never stops the user from answering;
  [Inbox-Prioritization.md → Manager composing](../Inbox-Prioritization.md#manager-composing)).
  _Approved 2026-12-04 by ZK (FM25 S7: the user's send wins, managerComposing, stop-manager)._
  _Approved 2026-12-28 (routine Design, under the operator's ruling of
  2026-12-21)_ for the field's shape: it is
  `{"manager", "since", "expiresAt"}`, from the live claim a Manager holds on the item in this
  server's claims (§ Claim an inbox item): the name of the Manager composing,
  as a record of its act would name it
  ([Manager-Agent.md → The record of a Manager act](../Manager-Agent.md#the-record-of-a-manager-act)),
  when it took the claim (a renewal keeps it) and when the claim lapses
  unless renewed. The claim's key (a scheduler's
  `evaluation-scheduler:<instance id>`, or a Manager session's id) stays
  inside the server, since a client can do nothing with it. It is absent
  while no Manager holds the item, while the operator holds it (the user's
  send or the stop action), and for a Manager session's hold of its own
  session, which composes no answer. The name is resolved when the claim is
  taken and kept with it, so the polled read costs nothing more (approval:
  pending).
  On a daemon's merged inbox a fleet item carries its owning server's
  value; a direct session's item on the hub carries none, since its claims
  are held at its origin, whose own inbox shows it.
- `nextChangeAt` is the next instant the order or an explanation changes on
  its own: a boost ends, or a cache starts expiring or goes cold. A client
  fetches again then (and the WebUI when its session list changes) instead of
  polling.
- The items come from each session's persisted wait state
  ([Session-Activity-States.md § The wait state is kept per session](../Session-Activity-States.md#the-wait-state-is-kept-per-session));
  the response never waits for a session's history to be read. On a
  single-user server two optional fields say how complete that state is
  (added 2026-11-18, milestone M16; a client that predates them ignores
  them):
  - `backfill: {"done": 4380, "total": 4612}`: the sessions whose wait state
    is complete, of all the server knows (its sessions and its recordings).
    Present while the server is still building the state of sessions it had
    before it kept one; absent once `done` reaches `total`, and on a server
    that keeps none.
  - `unknown: 232`: the sessions whose wait is not known yet (no state, or a
    `partial` one the backfill has not rebuilt yet: started by a live event,
    or left for rebuilding because a delivery or a failed mirror put its
    events out of order). They
    may be waiting without being listed. Absent when zero. The WebUI's inbox
    line shows it ("232 sessions not yet indexed"), as `ah health` shows the
    backfill.
- `cacheWarmth` is absent from an item whose session's estimate has not been
  computed yet; the server computes it in the background and a later read
  carries it.

<a id="claim-an-inbox-item"></a>

#### Claim an inbox item

- `POST /api/v1/inbox/items/{itemId}/claim`
- `DELETE /api/v1/inbox/items/{itemId}/claim`

A Manager about to decide a waiting item claims it, so that no other Manager
decides the same wait at the same time (operator decision, 2026-11-10;
[Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler),
"Which Manager evaluates which item"). The evaluation scheduler, a `smart`
loop's decision point and an agentic campaign manager all claim here.

- Body: `{ "claimant": "<session id of the deciding Manager>" }`.
- `200 OK` with `{ "claimant", "expiresAt" }` when the item was unclaimed, or
  already claimed by the same claimant (which renews it); `409 Conflict` with
  the current claim when another Manager holds it; `404 Not Found` when the
  item is not waiting (it was answered, or never existed).
- `400 Bad Request` when the body names no claimant.
- `DELETE /api/v1/inbox/items/{itemId}/claim?claimant=<session id>` releases
  the named claimant's claim and answers `204`; a Manager releases it when its
  decision is delivered or it defers. It is idempotent: releasing a claim the
  claimant does not hold (it lapsed, was released, or another Manager holds
  it) changes nothing and still answers `204`. A claim lapses on its own after
  `manager.claim-lifetime`, 10 minutes by default (operator decisions,
  2026-11-11 and 2026-11-12).
- The item ids are the ones `GET /api/v1/inbox` lists for this server's own
  items; claims are kept in memory, so a server restart, which ends every
  evaluation in flight, ends every claim too.
- A claim never refuses the operator: their answer ends the item and the
  claim with it.
- <a id="the-users-send-wins"></a>**The user's send wins.** _Approved 2026-11-26 by ZK (B35)._ The claim is a cost guard
  between Managers and never blocks the user. The user's send claims the
  item at send time and wins: it is never refused for a Manager's claim, it
  ends that claim, and it cancels the Manager's evaluation of the item, so
  nothing the Manager decides afterwards is delivered.
  _Approved 2026-12-04 by ZK (FM25 S7: the user's send wins, managerComposing, stop-manager)._
  - The user's send is a request to a route that answers a session
    (`POST /api/v1/sessions/{id}/prompt`, `/input`,
    `/permissions/{reqId}`, `/feedback/{request}/respond`,
    `/sudo-approvals/{rid}/decision`, `/domain-approvals/{rid}/decision`,
    and `POST /api/v1/tasks/{id}/feedback/{fid}/respond` for a request that
    names a session) by a caller that is neither an agent (a session
    capability token or an SDK token) nor a Manager (a token naming its
    Manager session). A person's UI credential is the user's.
  - Before the send is delivered, the server takes the session's items for
    the operator: every claim on them ends, whoever holds it, and for one
    `manager.claim-lifetime` a claim on any of them is refused `409` with
    `{"claimant": "operator", "expiresAt"}`. A send that fails gives the
    items back. The evaluations of the session's items that run on this
    server are cancelled at once: the Manager's turn is dropped (an LLM
    request ends, a spawned Manager session is ended) and its claim is
    released. A Manager session's hold of its own session is not a claim on
    an item and stands.
  - A scheduler on another server whose claim the send ended learns it when
    it renews its lease or asks for the claim again before delivering (the
    renewal is answered `409` naming `operator`), or when the item leaves
    the inbox it reads; either ends its evaluation, and the owner refuses
    its decision (`409 claim_not_held`) until then. A scheduler that finds
    the item held by `operator` does not evaluate it at that point: the
    point is used up, as a deferral's.
  - Through the substrate: a daemon that relays the user's send for a fleet
    session (§ Send Prompt to Existing Session) cancels its own evaluations
    of the session too, and the owning server, which receives the send on
    its own route, takes the items there. A hub relaying a prompt to a direct
    session's origin does the same, and the origin, which holds the item's
    claims, takes the relayed prompt as the user's send. Neither the fleet
    connection nor the reverse stream carries who sent the message, so a
    message an agent or a Manager sends through a relaying server's prompt
    route is taken as the user's at the owner.
- (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ See
  [Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler),
  "Sessions on other servers".)
  - A scheduler claims a fleet item here, on the server that owns it, and not
    on its own server. Its claimant is its per-server key, on the wire
    `evaluation-scheduler:<instance id>`, not one name shared by every server.
    The instance id is drawn afresh each time the scheduler's server starts
    (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._). It is not the machine's device id, which a hub and a
    daemon on one host under one OS user share. A restarted server claims
    under a new id, and its previous run's claims lapse. The key is a
    structure, so a tenant can be added to it later as a further segment of
    the string.
  - **The claim is a lease** (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._). A scheduler's claim here is the ordinary
    claim, with `expiresAt` set by this server's `manager.claim-lifetime`. The
    scheduler renews it with the same `POST` while its Manager decides
    (halfway between each taking and `expiresAt`), and asks for it once more
    just before it delivers. A renewal answered `409` ends its evaluation, and
    so does one it cannot get answered before `expiresAt`. Nothing here waits
    for a scheduler that stopped renewing: its claim lapses at `expiresAt`,
    whether the scheduler died, was cut off, or still holds the item in its
    own records because it cannot read this server (`degraded`). When it
    reads this server again it claims afresh.
  - **The item ids are the origin's** (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._). The id is `<session id>@<ms>`,
    where `<ms>` is the start of the wait as the session's origin recorded it
    (the timestamp of the event that began the wait). A server that holds the
    session by upload takes it from that event, not from when the event reached
    it, so a hub and a direct session's origin list, claim and release the item
    under one id.
  - <a id="who-may-claim"></a>**Who may claim** (the review of
    agent-upgrades; _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._). A claim, renewal or release under an
    `evaluation-scheduler:` claimant, and the decisions of § Deliver a Manager
    decision, come only from a server (a daemon or the hub) acting as a
    Manager's scheduler, over its fleet connection to this server. That
    connection presents its `[servers.<name>]` catalog entry's credential,
    resolved as `--server <name>` resolves it
    ([Self-Hosted-Fleet.md §3.5](../Self-Hosted-Fleet.md)): the access token
    of the `ah login` session stored for the entry's URL
    (`Authorization: Bearer`, renewed through its refresh token), else the
    entry's API key (`Authorization: ApiKey`), with `X-User-Id` when the entry
    names a `user_id`. This server validates it as any REST credential, and
    the item must be in the inbox that credential sees. Refused, with `403`:
    - a session capability token (`AhSessionToken`), as on every route that is
      neither a data endpoint nor a session tool or Manager route (the claim
      route is neither, whatever the claimant);
    - an SDK token (`AhSdkToken`), which the SDK route allowlist does not
      admit to either route, whatever the claimant;
    - a person's UI credential (`AhUiToken`, the WebUI's cookie), for a claim
      under an `evaluation-scheduler:` claimant and for a decision: a page
      does not act as a Manager's scheduler. No UI calls either route
      (the WebUI, the TUI and the GUI take no claims), and the operator's own
      answer goes through the routes that answer an item, which a claim never
      refuses (above).

    An agent session, which holds only the first two, can therefore neither
    take a scheduler's claim nor deliver a decision, on any server.

    <a id="a-manager-sessions-own-claim"></a>**A Manager session's own claim**
    (the operator: "Most likely the answer is that the manager can do most
    things a normal session can do"; _Approved 2026-12-06 by ZK (Manager session's own claim)._). A Manager session claims, renews
    and releases an item with its own credential, the Manager token of
    § A Manager's credential and the consent rule (an owner JWT with the
    signed claim naming the Manager session), as a scheduler does with its
    fleet connection's:
    - The claim is recorded under the Manager session's id, which this server
      takes from the token's signed claim. A body `claimant`, or a release's
      `claimant` query, that is absent or names that id is taken as it; one
      that names any other claimant, an `evaluation-scheduler:` key included,
      is refused with `403`. So a Manager session never takes, renews or
      releases a claim as a scheduler or as another session.
    - The item must be in the inbox the token sees (its tenant, as for any
      credential), else `404`, and the mandate in force for its session must
      cover the act the item asks for: `questions` for a question, `permissions` for a held
      permission gate, `all` for either (read as
      § A Manager's credential and the consent rule reads it). Otherwise
      the claim is refused with `403` (`manager_mandate_not_covered`, or
      `manager_mandate_unreadable`; approval: pending), as the scheduler takes
      no claim on an item the mandate does not cover. A release needs no
      check. An ended turn asks for a prompt, so its claim needs what
      a prompt needs (`continue`, or any category that implies it),
      and an item of any other kind (a login, an approval, a budget, async
      feedback, a sudo or egress gate, a requirement's approval, an interactive
      command, a call's verdict, an unreviewed note) is a person's to decide, which no mandate covers: a Manager's
      claim on it is refused with `403`. _Approved 2026-12-09 by ZK (Manager claim kinds)._
      ☐ Not built. _Approved 2026-12-10 by ZK (q7: Manager auto-answer of async feedback; user default set)._ (ah-manager-questions q7, amending the 2026-12-09 Manager claim kinds ruling; the operator, 2026-12-10: "Yes, when opted in"): async feedback leaves that list. An
      `async_feedback` item's claim needs `feedback` (or `all`) in the mandate
      in force for its session, since the Manager answering the agent's request is that
      category's act ([Agent-Question-Automation.md → the categories](../Agent-Question-Automation.md));
      otherwise it is refused with `403`, as above. A request
      that names no session (its item id is `feedback:<requestId>`) is decided
      under the mandate of its task's workspace (approval: pending). A
      Manager's claim on it needs `feedback` (or `all`) in that mandate, and is
      otherwise refused with `403`, as above. When it covers it, it is claimed, released
      and stopped as any item is, and the Manager answers it through
      `POST /api/v1/tasks/{id}/feedback/{fid}/respond`, which applies the same
      check. When it does not, a claim, its release and `stop-manager` by any
      other caller answer `404`, as for an `unreviewed_note`. Who created the
      task, and how its session was launched, neither widen nor narrow the
      mandate.
    - A direct session's item is claimed and released at its origin, as for
      any caller (below).
    - A Manager token never calls § Deliver a Manager decision: the Manager
      session answers through the consent-guarded routes it answers with.

    Every other session credential stays refused, as above. A `smart` loop's
    decision point and an agentic campaign manager claim this way, under
    their own session ids, when they run as Manager sessions; any other
    session takes no claim.

    **Decided: option (a)** _Approved 2026-11-26 by ZK (B36)._ The fleet connection's credential is the user's own: the
    `ah` CLI resolves the same token or key for `--server <name>`, so this
    server cannot tell the scheduler's call from the user's CLI call with the
    same credential, and a single-user server without REST authentication
    sees no credential at all (its loopback tenant-zero path, which a
    sandboxed agent cannot reach: the only daemon port its sandbox reaches is
    the token-only session listener). The claim route applies no role or
    scope check beyond the caller's inbox scoping. The interim rule is
    option (a): any user REST credential that sees the item is admitted, the
    scheduler's identity then being the claimant it names, which the server
    cannot verify; every agent credential is refused, and so is a UI
    credential, as above. Option (a) admits no caller the user's CLI is not
    already. The alternative, (b), is a credential only a server holds,
    such as a per-server key issued when the server is added to the catalog,
    or the machine's device identity as the daemon channel names it
    (`X-AH-Device-Id`, which is not a secret on its own); it is the one to
    revisit when the claimant gains its tenant segment, where one tenant's
    server must not claim as another's.

  - A claim on a direct session's item, and its release, are relayed to the
    session's origin down its reverse stream (request kinds `claimItem` and
    `releaseClaim`, § Daemon channel). The origin's answer is relayed
    unchanged. So the origin's own scheduler and every other scheduler see one
    claim. While no reverse stream of the origin is live, the answer is `503`
    `{"code": "origin_unreachable"}`, and no claim is taken. _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ The
    same holds for a renewal and a release. While the stream is down, a
    renewal is answered `503` `{"code": "origin_unreachable"}` and renews
    nothing, so the claim at the origin lapses at its `expiresAt` unless a
    renewal reaches the origin after the stream returns (a scheduler takes
    it as a renewal it could not get answered, "The claim is a lease"
    above); a release is answered the same `503` and releases nothing, and
    that claim lapses at the origin on its own. A relayed claim or release
    the origin does not answer within 4 s is answered `503`
    `{"code": "origin_no_answer"}`; the caller cannot tell whether it was
    taken, and a claim taken so lapses at the origin unless renewed. This
    server keeps no claim of its own for a direct session's item, so its
    own scheduler claims, renews and releases the item at the origin in the
    same way. _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ This
    server authorizes the caller itself (above) before it relays. The origin
    answers the relayed request as it answers a relayed prompt: as for a
    local caller that presents no credential, trusting the reverse stream it
    holds to this server and the claimant this server relays. It never sees
    the original caller's credential, and it applies the session rule of the
    `prompt` request kind (only a session it uploads to this server).

- Checking that the item waits costs that item, not the inbox (Hub Hot-Path
  Performance HHP-M3): the item id names its session and the start of its
  wait, so the server reads that session's wait state. An item of a session
  paused on a budget cap is folded with the others paused on the cap into one
  item named after one of them, and only for it is the whole inbox read.

<a id="stop-the-managers-activity-on-an-item"></a>

#### Stop the Manager's activity on an item

- `POST /api/v1/inbox/items/{itemId}/stop-manager`

The user stops a Manager composing an answer for an item (_Approved 2026-11-26 by ZK (B35)._ A button to stop the
Manager's activity; [Inbox-Prioritization.md → Manager composing](../Inbox-Prioritization.md#manager-composing)).
_Approved 2026-12-04 by ZK (FM25 S7: the user's send wins, managerComposing, stop-manager)._

- No body. `200 OK` with `{"itemId", "ended"}`, where `ended` is the
  Manager's claim it ended (`{"claimant", "expiresAt"}`), absent when no
  Manager held the item. `404` when the item is not waiting.
- The Manager's claim ends, its evaluation of the item is cancelled (as for
  the user's send, § Claim an inbox item, "The user's send wins"), and the
  item stays with the operator until its wait ends: every claim on it is
  refused `409` with `{"claimant": "operator", "expiresAt"}`, the
  `expiresAt` one `manager.claim-lifetime` from the refusal, and the
  scheduler does not evaluate it. A new wait of the session is a new item,
  which the Manager may evaluate. The item's `managerComposing` goes, and
  the inbox stream lists the item under `claims`. Stopping again answers
  `200` with no `ended`. The user may answer the item.
- Who may call: the user, as for any route that answers an item. A person's
  UI credential (`AhUiToken`, the WebUI's cookie) is admitted. An agent's
  credential (a session capability token, an SDK token) and a Manager's
  token are refused `403`, and nothing changes.
- Where it is taken: where the item's claims are held. On a hub, a direct
  session's item is stopped at its origin down its reverse stream (request
  kind `stopManager`, § Daemon channel), the origin's answer relayed
  unchanged, or `503` `{"code": "origin_unreachable"}` /
  `{"code": "origin_no_answer"}`. On a daemon, an item of a fleet session
  (one its fleet index lists) is stopped on the server that holds the
  session, over the daemon's fleet connection, and that server's answer or
  refusal is relayed. In both cases the relaying server cancels its own
  scheduler's evaluation of the item after the owner answered.

#### Attach the Manager's bundle to an item

_Approved 2026-12-18 by ZK (manager ask and the Secretary)._
([Manager-Agent.md → Enhancing a question before it is presented](../Manager-Agent.md#enhancing-a-question-before-it-is-presented);
`ah agent bundle`).

- `PUT /api/v1/inbox/items/{itemId}/enhancement`, body
  `{"bundle": DecisionBundle}` (§ Manager Conversations, `Turn`).
- `200 OK` with the item's `enhancement` record. The bundle replaces any earlier
  one; `verdict: ready` sets `ready`, and the held notification is released when the
  Manager presents the item (its draft, reframe or pass-on); `refine` sets
  `refining`. `400` for a malformed bundle, and for `refine` on an item with no
  revisable feedback request (a held question). `404` when the item is not waiting.
  `409` when the operator holds the item (the user's send or `stop-manager`): the
  operator's answer ends the Manager's work on it.
- Who may call: a Manager's token, while the item's claim is held for that
  Manager's evaluation (§ Claim an inbox item); the route is on the Manager
  token's allowlist and needs no consent from the item's session. Every other
  credential is `403`.
- The `refine` comment to the asker is a separate call,
  `POST /api/v1/tasks/{taskId}/feedback/{feedbackId}/comments`
  ([Agent-Feedback.md → Comments and in-place revisions](../Agent-Feedback.md#comments-and-in-place-revisions)),
  which the server records with author `manager` for a Manager's token, with the
  Manager's name and a link to the token's Manager session
  ([Manager-Agent.md → The record of a Manager act](../Manager-Agent.md#the-record-of-a-manager-act)).

<a id="deliver-a-manager-decision"></a>

#### Deliver a Manager decision

(_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ See
[Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler),
"Sessions on other servers".)

- `POST /api/v1/sessions/{id}/manager-decision`

A Manager's scheduler on another server sends the decision it made about an
item of this server's session. Only the decision crosses servers. This server
does not run the Manager: it is the authority over the session's wait and
consent, and it delivers the decision as its own scheduler would.

Request:

```json
{
  "itemId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7@1793826000000",
  "requestId": "fb-01HVZ6…",
  "kind": "blocked_question",
  "action": { "action": "answer_blocking_question", "answer": "JWT (Recommended)" },
  "claimant": "evaluation-scheduler:<instance id>",
  "managerSessionId": "01HVZ7…",
  "operationId": "sdo-01HVZ6…"
}
```

- `itemId`, `kind` and `requestId` (when the item has one) name the wait the
  decision was made for, as `GET /api/v1/inbox` listed them. `action` is the
  Manager's decision (`ManagerAction`). `claimant` is the key the decision's
  claim was taken under. `managerSessionId` is optional (approval: pending): the
  Manager session that made the decision, which the delivered decision's
  record links to; without it the record names the Manager alone
  ([Manager-Agent.md → The record of a Manager act](../Manager-Agent.md#the-record-of-a-manager-act)).
  `operationId` is optional. With it, a retry names
  the same delivery, and the delivery is done at most once.
- **Who may call** (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._). Only a server acting as a Manager's scheduler,
  with the credential of its fleet connection, as for a claim
  (§ Claim an inbox item, [Who may claim](#who-may-claim), option (a) as
  decided). A session capability token, an SDK token or a UI
  credential is refused with `403`, so no agent session and no page can
  answer a session through this route.
- **At most once** (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._).
  Before the checks below, the server looks up the delivery's `operationId`
  among the decisions it carried out. A retry of a delivered decision under
  the same `operationId` (and the same `itemId`) is answered as the first
  delivery was, and nothing more is delivered. An `operationId` whose
  delivery is being carried out now, or that named a delivery for another
  item, is answered a plain `409` (`{"code": "conflict"}`, the error form
  of every other route) and nothing is delivered; the first is retried once
  that delivery ends, the second is a caller's error.
- **An item already answered** (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._). Once the server delivered a decision for an item (the same
  `itemId` and `requestId`), from this route or from its own scheduler, it
  refuses every further decision for it, whatever its `operationId` and
  `claimant`, with `409` `{"code": "no_longer_waiting"}`, until the item
  leaves the inbox. A native agent's question stays listed until its
  recorder reports the session resumed, after the answer reached it; in that
  window the item's claim is already released, and a second scheduler may
  claim it. The refusal is what keeps that scheduler's decision from
  answering the question a second time. A second decision for the item
  arriving while the first is being delivered is answered a plain `409`, as
  above, and is not delivered.
- The server checks, in order:
  1. The claim on `itemId` is held by `claimant`. Otherwise the answer is
     `409` `{"code": "claim_not_held", "claim": <the current claim, if any>}`.
  2. The session still waits on the item (the same id, kind and `requestId`,
     and a status that does not end the wait). Otherwise the answer is `409`
     `{"code": "no_longer_waiting"}`.
  3. The [consent rule](../Manager-Agent.md#the-consent-rule) admits the action:
     the mandate in force for the session, as this server reads it, covers it.
     This is checked against this server's own reading, not the verdict the
     caller read. An action outside the mandate, or any action while the
     mandate cannot be read, is not delivered (approval: pending). The answer is `200` with
     `outcome: "deferred"` and `reason: "not_consented"`.
     _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ A session held on its
     question (a `blocked_question` or `permission_gate` item) receives only
     an answer, since whatever reaches it is taken as its reply
     ([Agent-Question-Automation.md → Delivering to a held question](../Agent-Question-Automation.md#delivering-to-a-held-question)).
     Any other action the mandate permits is not delivered to it either; the
     answer is `200` with `outcome: "deferred"` and
     `reason: "held_on_question"`.
- Then it delivers the decision through `Session::deliver`
  ([Manager-Agent.md → How a decision is delivered](../Manager-Agent.md#how-a-decision-is-delivered)),
  as from the Manager.
- **A direct session** is delivered by its origin. The server sends the
  request down the origin's reverse stream (request kind `managerDecision`,
  § Daemon channel) with the caller's `operationId`, or one it generates.
  The origin makes the checks above itself and delivers the decision
  through the session's recorder, recording the Manager as its deliverer and
  the deciding Manager session when the request names it. It never relays it further. The server
  relays the origin's status and body unchanged. `503`
  `{"code": "origin_unreachable", "operationId"}` and
  `{"code": "origin_no_answer", "operationId"}` mean what they mean for a
  prompt (§ Send Prompt to Existing Session). _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ This server authorizes the
  caller before it relays (above). The origin answers the relayed request as
  for a local caller that presents no credential, as it answers a relayed
  prompt: it trusts the reverse stream it holds to this server and the
  `claimant` relayed in the body, and never sees the original caller's
  credential. Its own checks (the claim, the wait, the consent rule under its
  own reading of the mandate) are what decide the delivery.
- **Two schedulers, one answer** (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._). When two schedulers (a daemon's and
  the hub's, say) evaluate one item, only one claim on it succeeds at its
  owner, and the other scheduler is refused the claim and passes over the
  item. A scheduler that sends a decision without holding the claim (its
  claim lapsed while its Manager decided and the other took the item) is
  answered `409` `{"code": "claim_not_held"}` and nothing is delivered. A
  scheduler that claims the item after the other's decision was delivered,
  while the item is still listed, is refused its decision as for an item
  already answered (above; _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._).
  The session gets exactly one answer.

Response `200 OK`:

```json
{
  "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "itemId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7@1793826000000",
  "operationId": "sdo-01HVZ6…",
  "outcome": "delivered"
}
```

- `outcome` is `delivered` or `deferred`. A deferred decision carries
  `reason`: `not_consented` (the mandate does not cover the action, or
  cannot be read; the code keeps its name) or (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._)
  `held_on_question`.
- `404` for a session the caller cannot see. `400` for a body without
  `itemId`, `kind`, `action` or `claimant`.

<a id="inbox-stream"></a>

#### The inbox stream

- `GET /api/v1/inbox/events`

Server-Sent Events that tell a reader of `GET /api/v1/inbox` when to read it
again, so that no reader polls it (Hub Hot-Path Performance HHP-M3, the "push,
not poll" rule of [§ Hot-path performance architecture](#hot-path-performance-architecture);
shape agreed with the Manager's evaluation scheduler, FM25, 2026-11-24). It
accepts the same credentials, scoping and `org_id`/`project_id` filters as
`GET /api/v1/inbox`, a daemon's fleet credential among them, over a
long-lived connection. A keep-alive comment is sent every 15 s.

The stream notifies; it does not carry items. Ranking moves with time (cache
warmth, budget windows), so only a fresh read orders them. A reader:

1. connects, and reads `GET /api/v1/inbox` on the first frame, a `resync`;
2. reads it again on every `changed` frame, and at the `nextChangeAt` the
   last frame or read gave;
3. while the stream is down, reconnects, and polls at most every 60 s.

Frames (`id` is `<epoch>:<seq>`; `seq` counts the connection's frames from
1; the epoch is the server process'):

```text
event: resync
id: 3f6c2a9d1e0b4c77:1
data: {"epoch":"3f6c2a9d1e0b4c77","seq":1,"reason":"connected","nextChangeAt":"2026-11-24T21:03:40Z"}

event: changed
id: 3f6c2a9d1e0b4c77:2
data: {"epoch":"3f6c2a9d1e0b4c77","seq":2,"left":["01HVZ6K9T1N8S6M3V3Q3F0X5B7@1793826000000"],"claims":["01HW0A2…@1793826400000"],"reasons":["left","claim"],"nextChangeAt":"2026-11-24T21:03:40Z"}
```

- `resync`: read the inbox again. `reason` is `connected` (a new connection),
  `reconnected` (the request carried a `Last-Event-ID`: the stream keeps no
  history of a reader's inbox, so every reconnection, of this epoch or
  another, starts over) or `recovered` (the inbox could not be read for a
  while, and can again).
- `changed`: the caller's inbox differs from what the previous frame
  described. `entered` lists the items listed now that were not; `left` the
  items no longer listed, whatever ended them (answered, dismissed, the
  session ended or deleted, folded into a budget item), so a scheduler ends
  its claim on them at once; `claims` the items still listed whose claim was
  taken, renewed, released or lapsed. _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._
  A Manager starting or ending its composition of an item
  (its `managerComposing`), and the operator taking an item (the user's
  send, the stop action), are claim changes; the evaluation scheduler's own
  claim wakes the stream as a claim through the route does. `reasons` names the kinds of change
  (`entered`, `left`, `claim`, and `rank` for a change of order or of
  `nextChangeAt`). Empty lists are omitted.
- The server reads the caller's inbox when something that can change it
  happens (an event that changes what a session waits on, a session's status,
  a claim, `nextChangeAt`, a claim's lapse, and at the latest every 30 s),
  gathering a burst for 250 ms and reading at most once a second per
  connection; that read costs the waiting items, not the history. A frame is
  sent only when something changed.
- On a daemon whose `GET /api/v1/inbox` merges its fleet's items, the stream
  covers the daemon's own items; each fleet server's own stream covers its
  items.

<a id="inbox-cursors"></a>

#### Inbox cursors (FES-M0 for FES-M13)

<!-- cspell:ignore asynchronity (the operator's word, quoted verbatim) -->

> **Status:** ✓ FES-REQ11 and the cursor contract below approved by the
> operator, 2026-11-26. The latency mechanism in § Fast Next and Prev is ☐
> proposed, awaiting operator approval, and so are the clarifications marked
> ☐ below (FES-M13, 2026-11-27). Being implemented on branch `fes-m13` (FES-M13
> of `milestones/2026-11-03-Front-End-Surfaces.milestones.org`); not landed. It gives
> the shared cursor of [Inbox-Prioritization.md § CLI and Streaming](../Inbox-Prioritization.md#cli-and-streaming)
> ("server state per user: the item it is on and the items it visited") a wire
> contract, so that every front-end walks the inbox with one cursor.
>
> OPERATOR DIRECTION (2026-11-26, Note 349): FES-REQ11 approved; one walk per
> user across devices; Prev at the first item wraps to the last. On FES-REQ11,
> verbatim: "Server-side cursors are fine, but ideally they won't slow down the
> transitions. Either the server will hand in advance what the client should
> switch to on the next few next/prev presses or we introduce some
> asynchronity in the book-keeping to keep it fast."
>
> OPERATOR DECISIONS (2026-11-30, Notes 716 and 717, relayed by the manager
> from agent-upgrades and confirmed by the operator to the manager directly):
> FES-REQ11 approved as written. The inbox default cursor is per user across
> all devices: `default` is not keyed by `X-AH-Device-Id`; named tool cursors
> stay as drafted. Prev past the start wraps to the last item of the order
> (operator, 2026-11-27, confirmed 2026-11-30).

**✓ FES-REQ11: Any front-end continues the operator's walk through the inbox
where another left off** (approved, operator, 2026-11-26; confirmed as
written, operator, 2026-11-30). Why: the operator
moves between the WebUI, the TUI, a terminal and CodeTracer and expects Next and
Prev to mean the same thing in each. Observed: pressing Next in the WebUI and
then Next in CodeTracer opens the second item in the inbox's order, not the
first again; Prev in CodeTracer then returns to the first.

**Design requirement (from the operator's direction of 2026-11-26): a Next or
Prev press never waits on a server round-trip.** The front-end switches to the
next item at once, from what it already holds; the server's bookkeeping follows
asynchronously. Serves: FES-REQ11.

- `POST /api/v1/inbox/cursors/{name}/next`
- `POST /api/v1/inbox/cursors/{name}/prev`

Same credentials, scoping and `org_id`/`project_id` filters as
`GET /api/v1/inbox`. `{name}` names a cursor of the caller: `default` is the
caller's one walk through the inbox, shared by all of the caller's devices and
front-ends and not keyed by the device (`X-AH-Device-Id`) (operator,
2026-11-26, confirmed 2026-11-30), and any other name (`[a-z0-9-]{1,64}`) is a
cursor a tool keeps for itself. A cursor is created on first use, holds the item
it is on and the stack of items it visited, and lives in the server's store, so
it survives a restart. Serves: FES-REQ11.

- `next` moves to the first item of the selector's current order
  ([§ Next-Item Selector](../Inbox-Prioritization.md#next-item-selector)) that is
  not the item the cursor is on, and pushes the item it was on onto the visited
  stack. With no other item waiting the cursor is unchanged and `item` is
  `null`.
  - ☐ Clarification (proposed, FES-M13, 2026-11-27): "not the item the cursor
    is on" is read as "neither the item the cursor is on nor one visited in
    the current lap". Read literally, three items A, B, C walk A, B, A, so
    Next could never reach C while the operator views items without answering
    them. When every listed item has been visited in the lap, `next` starts a
    new lap at the top of the order. An item that enters the inbox ahead of
    the walk is visited next.
- `prev` pops the visited stack to the most recent item that is still listed,
  skipping and discarding items that left the inbox (answered, dismissed, their
  session deleted). At the first item, with nothing left on the stack, Prev
  past the start wraps to the last item of the order (operator, 2026-11-27,
  confirmed 2026-11-30).
  With no item at all, `item` is `null`.
  - ☐ Clarification (proposed, FES-M13, 2026-11-27): with nothing left on the
    stack, `prev` steps one place back in the order from wherever the cursor
    is, so the wrap from the first item to the last is the case at the top.
    A cursor never moved, or on nothing, goes to the last item. The item
    `prev` leaves is not pushed: Next from the item `prev` landed on goes
    forward again. When the only item listed is the one the cursor is on,
    `prev` is unchanged and `item` is `null`, as `next` is. The stack keeps the
    256 most recent items; Prev past them steps back through the order.
- An item that leaves the inbox stays on no cursor: a cursor on it moves to
  nothing, and the next `next` starts from the top of the order (☐ skipping
  the items visited in the current lap, as above).
- ☐ The request body is optional. An empty body, or `{}`, is a move by the
  rules above. The only fields are the two of § Fast Next and Prev,
  `{"expectedVersion": <n>, "landedOn": "<item id>"}`, both optional. A body
  that is not that object (malformed JSON, or an unknown field such as
  `landed_on`) is `400`, so a client never believes it sent a field the server
  ignored.
- The answer is `200` with
  `{"item": <the inbox item, as GET /api/v1/inbox lists it> | null, "visitedDepth": <n>, "cursorVersion": <n>, "ahead": {...}}`
  (`ahead`: see below). ☐ `item` is `null` exactly when there was nowhere to
  move, and the cursor, its version included, is then unchanged.
  `cursorVersion` counts the cursor's moves: `0` for a cursor never moved,
  plus one for each move. `visitedDepth` is the length of the visited stack.
- ☐ A move whose `expectedVersion` is stale (another device moved the cursor
  first) is not refused. It is answered `200` like any other: the server
  ignores `landedOn` and moves by the rules above from the cursor's current
  state, so `item` may differ from `landedOn`. The client tells the two apart
  by comparing `item.id` with the `landedOn` it sent (§ Fast Next and Prev,
  point 3, says what it then shows). There is no `409`: two presses on two
  devices both apply, one after the other.
- ☐ A cursor name that is not `default` or `[a-z0-9-]{1,64}` is `400`.
- ☐ Reading a cursor without moving it: `GET /api/v1/inbox?cursor=<name>`
  answers the inbox as usual plus a top-level `cursor`, the cursor's position:
  `{"name": "<name>", "itemId": "<item id>" | null, "visitedDepth": <n>, "cursorVersion": <n>, "ahead": {...}}`.
  `itemId` is `null` for a cursor never moved and for one whose item left the
  inbox, and a cursor never moved reads as version `0`, depth `0`. This is the
  only cursor read: there is no separate cursor endpoint, so a front-end reads
  the order and its position together, from one ranking. Without `?cursor=`
  the inbox carries no `cursor`.
- A move is told to other readers by the inbox stream: a `changed` frame with
  `reasons: ["cursor"]` and `cursors: [{"name", "itemId", "cursorVersion"}]` on
  each of the caller's streams, so a front-end showing the cursor's item
  follows a move made in another (Serves: FES-REQ11).
  - ☐ Each `cursors` entry is the whole position object of
    `GET /api/v1/inbox?cursor=`, `visitedDepth` and `ahead` included. Its
    `ahead` is the one the mover's answer carried, computed over the inbox the
    move read. The frame is sent as soon as the move is written, not after the
    250 ms coalescing and the one-second least interval that the stream's
    inbox reads keep. It goes to the streams of the same user in the same
    organization, whatever their `org_id`/`project_id` filters, since the
    cursor is the user's. A move announced before a connection's `resync` is
    not sent on it: the reader reads its cursor on the `resync`. A stream that
    falls behind the moves starts its reader over with a `resync`.
- ☐ Whose cursor: the caller's user, as the credentials identify it (on a
  single-user server, the user an API key maps to or the cooperative
  `X-User-Id`). A single-user server's operator who names no user has one
  walk, which is the one every unnamed client shares.
- ☐ A multi-tenant server keeps no cursors and answers `404` to both endpoints
  and to `?cursor=`. Its inbox reads the per-session wait state, which no
  hosted serving path serves yet, and the cursors' table takes the same
  unserved posture (`inbox_cursors` in `UNSERVED_TENANT_TABLES`).
- The mock server serves both endpoints for fleet scenarios
  ([Scenario-Format.md § Fleet scenarios](../Scenario-Format.md#fleet-scenarios-fes-m0)).

##### Fast Next and Prev (☐ proposed, awaiting operator approval)

Serves: the design requirement above, and FES-REQ11.

1. **Targets in advance.** Every cursor answer, every `GET /api/v1/inbox`
   response read with `?cursor=<name>`, and every `changed` frame with a
   `cursor` reason carry `ahead`:
   `{"next": [<item id>, …], "prev": [<item id>, …], "basedOn": <cursorVersion>}`,
   the ids the next three `next` presses and the next three `prev` presses
   would land on if nothing changed in between, computed with the same rules
   (the selector's order, the visited stack, the wrap). The items themselves are
   the ones the reader already holds from `GET /api/v1/inbox`.
2. **The press is local.** On Next or Prev the front-end switches at once to
   the first id of `ahead.next` or `ahead.prev`, shifts its local `ahead`, and
   sends the matching `POST …/next` or `…/prev` with
   `{"expectedVersion": <the cursorVersion its ahead was based on>, "landedOn": <the id it switched to>}`
   without waiting for the answer. In a burst of presses from one `ahead`, press
   _k_ sends `basedOn + k − 1`, the version the presses before it leave, so
   each is current when it arrives and lands where the screen already is.
   Presses made before an answer arrives queue in order behind it; with three
   ids each way a burst of up to three presses never waits. Shifting `ahead`
   (☐ FES-M13, 2026-11-27): after a Next from item X, `next` drops its first id
   and `prev` becomes X followed by the first two ids of the old `prev`, which is
   exactly where Prev goes. After a Prev, `prev` drops its first id and `next`
   is empty until the answer (or the stream's frame) brings a new `ahead`,
   because which items a lap has visited is the server's.
3. **Reconciled on the stream.** The server applies the move, records
   `landedOn` as the cursor's item when `expectedVersion` is current (so the
   server agrees with what the operator sees), and otherwise applies its own
   rules from the current state. Either way it bumps `cursorVersion` and sends
   the new position and `ahead` on the inbox stream. A front-end whose screen
   differs from the reconciled item does not jump away from what the operator is
   reading: it keeps the item on screen, takes the new `ahead`, and the next
   press continues from the server's position.
4. **Empty or stale ahead.** When `ahead` in a direction is empty (the reader
   has pressed past it, or the inbox changed under it) the press waits for the
   answer, the one case where it does; the front-end shows the press as pending.
   This happens only on bursts longer than three presses or right after a
   change to the inbox.

<a id="viewing-heartbeat"></a>

#### Viewing heartbeat

- `PUT /api/v1/sessions/{id}/viewing`

Tells the server that the operator is looking at the session now (operator
decision, 2026-11-10;
[Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler)).
Every surface that shows a session's waiting item sends it while the item is
visible: the WebUI task page, the TUI, the inbox detail and
`ah session attach`. While a heartbeat for the session is live, the Manager's
evaluation scheduler holds the item the session waits on, and the hold lapses
about 60 seconds after the last heartbeat.

- No request body. `204 No Content`; `404 Not Found` for a session the caller
  cannot see (the session list's scoping). It is idempotent and records
  nothing on the session's timeline: it is not an answer and moves no
  timeline.
- The hold lasts 60 s after the last heartbeat, and a surface sends one every
  20 s while the item is visible (operator decision, 2026-11-11).
- ☐ The heartbeat is also how the server learns the operator's last
  interaction with the session (FM9, 2026-12-21; § Inbox, `familiar`): a run
  of heartbeats lasting `inbox.familiarity-dwell` records one, and
  `?attach=true`, which `ah session attach` sends while its terminal is
  attached, records one at once. Other surfaces send no query. The query
  changes nothing about the hold.

#### Proposals (write-gated connector tool calls)

- `POST /api/v1/proposals`
- `GET /api/v1/proposals`
- `GET /api/v1/proposals/{id}`
- `POST /api/v1/proposals/{id}/approve`
- `POST /api/v1/proposals/{id}/reject`

The Connector Tool Gateway's server half
([Department-SaaS-Connectors.md](../Department-SaaS-Connectors.md#read-only-default-vs-write-gated-tool-policies)).
A write-gated tool of a Department SaaS connector is never run by the agent that
calls it: `POST /api/v1/proposals` holds the call, and `approve` runs it, once.
The surface exists on single-operator servers only (a multi-tenant server
answers `404`): the integration action an approval runs is the operator's own,
with the operator's credentials, as for `integration` operations
([Graph-Workflows.md](../Graph-Workflows.md)).

`POST /api/v1/proposals` (the gateway):

```json
{
  "extension": "stripe-finance",
  "tool": "stripe.refunds.create",
  "arguments": { "amount_usd": 150, "charge": "ch_123" },
  "session_id": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "supporting_documents": ["departments/finance/inbox/stripe/ch_123.json"]
}
```

The request names the connector and the tool, never the tool's tier: the server
loads the connector's `[connector_policy]` from its own Extension store and
re-evaluates it, so a client cannot present a write-gated tool as another kind.
The request names no workspace either: `session_id` is required and must name a
live session the server knows in the caller's tenant, and the proposal is held in
the workspace the server recorded for that session, routed by that workspace's
org configuration (a `workspace_path` a caller sends is ignored). A blank
`session_id` is `400`, an unknown or ended session `403`, and a session with no
recorded workspace directory `422`; none of these answers names a path.
Anything that is not a write-gated tool of that connector is `422`; an
`amount_field` that yields no JSON number (missing, `null`, a string, negative)
is `400`, because a spend that cannot be measured cannot be checked against an
envelope. A workspace whose `[org]` configuration does not resolve is `422`; the
configuration's error is logged by the server, not returned to the caller (the
requesting agent). The answer is `201`, the structured result the agent receives in place
of the tool's own:

```json
{
  "status": "proposal_queued",
  "proposal_id": "prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B",
  "artifact_path": "departments/finance/outbox/refunds/prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B.md",
  "approval_category": "spend.approve",
  "proposal": { "...": "the Proposal below" }
}
```

A `Proposal` (snake_case) carries `id`, `extension`, `department`, `tool`,
`approval_category`, the exact `arguments` that run on approval, `amount_usd`,
`session_id`, `artifact_path`, `summary`, `supporting_documents`, `created_at`,
the approval `routing` (`category`, `amount_usd`, the escalation `chain` of
roles, each `levels[]` entry with its `people`, the `covering` subset whose spend
envelope covers the amount and `role_covers`, `notify_level`, and an `outcome` of
`unrestricted`, `routed`, `envelope_exhausted` or `no_approver`), `status`
(`pending`, `approved`, `rejected`), the `decision` (`subject`, `person`, `at`,
`note`, and `credential`: which local-owner proof decided, `approver_token`,
`gui_token` or `webui_session`, absent for a signed-in principal and on
decisions recorded before it existed), `escalations[]`, ☐ the approved
`target` (the integration action, or the Extension, and the executor
credentials the call would use;
[Department-SaaS-Connectors.md → Approval Proposals](../Department-SaaS-Connectors.md#approval-proposals),
"The approved target"; not built:
[record](../../issues/2026-11-30-an-approved-connector-proposal-runs-against-whatever-target-is-configured-at-send-time-not-the-one-its-approver-saw.org)), and `execution`:

| `execution.state` | Meaning                                                                                                   |
| ----------------- | --------------------------------------------------------------------------------------------------------- |
| `not_started`     | Not approved (or rejected): nothing was sent.                                                             |
| `executing`       | An approval claimed the effect and has not recorded its outcome.                                          |
| `executed`        | The receiver answered 2xx: the effect happened exactly once. `receipt` says how.                          |
| `failed`          | The effect did not happen. `retryable` is true only when nothing was sent (approve again to retry).       |
| `ambiguous`       | The call may have reached the receiver and no answer came back, and the registration gives no safe retry. |

`GET /api/v1/proposals` lists proposals oldest first, filtered by `?department=`
and `?status=`; `GET /api/v1/proposals/{id}` returns one (`400` for an id that is
not `prop_` and a ULID, `404` for none).

**Who may read.** ☐ Proposed (2026-11-30; not built:
internal issue record). A proposal, its receipt included, is readable by the
session it is bound to (its session capability token, `AhSessionToken`) and by
the people who may decide it (the category's escalation chain and its grant
holders, identified as under "Who may decide" below). Any other session's `GET`
answers `404`, and `list` omits the proposal.

`POST /api/v1/proposals/{id}/approve` and `…/reject` take `{ "note": "…" }`; a
rejection needs a non-empty note (`400`). Both answer the updated `Proposal`.

- **Who may decide.** The authenticated principal is mapped to an organization
  person through `ah_user_ids` in the proposal's workspace's merged `[org]`
  configuration. A person in the category's `[escalation]` chain, or holding the
  category's grant, may decide; anyone else gets `403`. Approving a proposal with
  an amount also needs the person's own `[spend]` envelope to cover it. An
  unauthenticated caller on the single-user default tenant is the local owner and
  holds every grant ([Organizational-Context.md](../Organizational-Context.md))
  **only when it sends the local approver credential** in the
  `X-AH-Proposal-Approver` header (the `approver.token` file of the connector
  proposal directory, which every sandbox hides); without it the decision is
  `403` and nothing changes, so a sandboxed agent that reaches the API
  unauthenticated cannot approve or reject its own proposal. The server only
  reads the credential: it is created with the directory by its owner before any
  session can launch (the daemon at startup), never by a request, and a request
  against a directory that does not exist fails without creating it.
- **The GUI token (operator decision Q).** On a single-user server the
  person's GUI token of SDS5 is a second proof of the local owner
  ([Department-SaaS-Connectors.md → Approval Proposals](../Department-SaaS-Connectors.md#approval-proposals),
  "The WebUI decides as the local owner"): a decision from a caller with no
  signed-in principal is also accepted with a valid
  `Authorization: AhUiToken <token>`, and records `credential: gui_token`. A
  bearer header is not ambient, so it needs no CSRF proof. An invalid or
  expired token is no credential: without the approver credential the
  decision is `403`. The Electron GUI adds its token to these two `POST`s only.
  A multi-tenant server answers `404` whatever is presented. _(Approved
  2026-11-15 by operator, relayed by fm-mgr; this wording agent-proposed,
  approval pending.)_
- **The WebUI's session cookie, from the WebUI's own page (operator decision
  Q).** On a single-user server a decision whose only UI credential is the
  signed-in WebUI's live `ah_ui_session` cookie is also accepted as the local
  owner's, under the SDS5 CSRF rule for a state-changing cookie request: it
  must carry `Sec-Fetch-Site: same-origin` (required, not tolerated when
  absent) and `X-AH-Requested-With: webui`, the custom header that forces a
  CORS preflight the daemon grants to no other origin. It records
  `credential: webui_session`. The cookie without both headers (alone, with
  one of them, on a `same-site` or `cross-site` fetch, with another
  requested-with value), or an expired or forged cookie, is no credential:
  without the approver credential the decision is `403`, its `detail` naming
  the cookie and the rule, and nothing changes. With REST authentication
  configured the accepted cookie is admitted as the deployment owner's, as
  the GUI token is. The REST client sends `X-AH-Requested-With: webui` on
  these two `POST`s. No sandbox can read the cookie from the person's
  browser: the Linux sandbox hides the browsers' profile directories, which
  hold their cookie stores
  ([Local-Sandboxing-on-Linux.md § 5.2](../Sandboxing/Local-Sandboxing-on-Linux.md)).
  A multi-tenant server answers `404` whatever is presented. _(Operator
  decision Q approved 2026-11-15 and the cookie-store masking 2026-11-19, by
  operator, relayed by fm-mgr; this wording agent-proposed, approval
  pending.)_
- **Over the envelope is escalation, not approval.** Approving above the caller's
  envelope is `403` and is recorded on the proposal (`escalations[]`); the next
  chain level whose envelope covers the amount is sent a `DraftApproval`
  notification. A proposal is routed past levels that cannot cover its amount
  from the start, so the first notification already goes to a level that can
  approve.
- **Executed once.** Approval claims the effect and the decision in one
  compare-and-swap transition in the server's proposal store, then sends the
  held call to the integration action registered under the tool's name (`[operations.integration-actions."stripe.refunds.create"]`) as
  an MCP `tools/call` JSON-RPC request, with the proposal id as its
  idempotency key. An approval whose tool has no registered action is `422` and
  claims nothing. A second approval, or a rejection, of a decided proposal is
  `409`; so is an approval of one already executed. A lost answer is recovered
  only as the registration allows (re-sent under the same key to an `idempotent`
  receiver, or looked up through its `reconcile-url`); otherwise the effect is
  `ambiguous` and **is not re-sent**, because that could do it twice. A `502`,
  `503` or `504` answer is treated as a lost answer, not as a failure: a gateway
  in front of the connector may have forwarded the call. Each claim of the
  effect has a random token and a lease of at least the executor's worst-case
  send time; an approval whose claim lapsed and was taken over cannot record its
  outcome over the newer claim's, and answers `409`. Every claim and its outcome
  is kept in the proposal's effect log.
- **A session under a third-party grant: not sent.** A call run against the
  connector's own stdio server is planned with what the server's own record of
  the requesting session says: the trust class, grant marker and frozen
  connector binding list its launcher registered, kept once per session and
  never changed
  ([Department-SaaS-Connectors.md → The out-of-uid broker for connector hosts (M8)](../Department-SaaS-Connectors.md#the-out-of-uid-broker-for-connector-hosts-m8),
  items 3 and 6, decisions D6 and D7). When that record puts the session under a
  third-party grant, the call is not sent: the approval answers the `Proposal`
  with `execution.state: "failed"`, `retryable: true` and a `dispatch_failed`
  receipt whose `response` names the refusal `third_party_approved_call_not_sent`
  and rule 9, and no connector server is started, as long as no connector
  broker service binds the call: such a call binds only through that service,
  never through the launcher broker. A session with no record is refused the same
  way (`unregistered_session_approved_call_not_sent`) only when the server's
  own process carries the third-party grant marker (`AH_THIRD_PARTY_GRANT`);
  on any other server it runs as a trusted-local session's call. A record that cannot be read back
  refuses the approval with `422`, claiming nothing.
- **The artifact.** `departments/<dept>/outbox/…/prop_<ULID>.md` is the
  human-readable view. The decision and the execution receipt are appended to
  it after the effect has run and its outcome is in the proposal store, through
  one handle that refuses a symlink, a FIFO and a multiply linked file; an append
  that fails or stalls is logged and never delays or changes the effect. What
  runs is the call recorded in the server's own database (the proposal store:
  `connector_proposals` and its effect log `connector_proposal_effects`, on
  SQLite and PostgreSQL alike), never the workspace file, which the requesting
  agent can edit. A proposal the server cannot record is not held (`500`), and
  its artifact is removed.
- **Capabilities (approved 2026-11-28 by operator (relayed by fm-mgr);
  2026-11-16, revised 2026-11-24 to APR-REQ7 to APR-REQ11 of
  Interactive-Login-Requests.md; mostly not built).** A
  held call needs one capability, which the server selects from the rule in its
  own Extension store and the trusted option values (a `capability` in the
  request is ignored). The server resolves the call's effect for its capability
  and tier: `denied` is `403` `capability-denied` and holds nothing (its
  `errors` name `capability`, `key` and `policy_revision`);
  `unattended` within the entry's limits settles the proposal by the policy
  (`decision.kind = policy`); `approval` holds it for a person or a covering
  session grant. The route also accepts a read-tier tool whose effect is
  `approval` (today `422`). The `Proposal` gains `capability`,
  `capability_selection`, `tier`, `context`, `origin`, `operation`,
  `decision.kind`, `decision.policy`, `runs_at`, `cancelled` and
  `routing.chain_key`, and keeps `approval_category` as the capability's
  bundle; `session_id` is absent on a trigger-origin proposal. A client that
  lists the server capability `proposals.policy-settlement` gets
  `proposal_executed` (with the tool's result, for a window of `0`),
  `proposal_executing` or `proposal_scheduled` beside `proposal_queued`.
  `GET /api/v1/proposals` gains `?capability=`, `?context=` and
  `?settled_by=`. The decide route checks the effect again (built): approving
  a call the policy now denies is `403` `capability-denied`, with the same
  `errors`, and sends nothing. A pending proposal, and an approved one no
  attempt may have sent, is then rejected by the policy: `status` `rejected`,
  `execution.state` `not_started`, and a `decision` with no `person`, the
  `note` "denied by policy, revision N" and the `subject`
  `policy:<policy id>@<revision>` (`policy:default@<revision>` when the
  workspace has no policy record). An approved call an earlier attempt may
  have sent stays `ambiguous`, its `reason` naming the capability, and is
  never sent again. Rejecting is never checked. Revised 2026-11-27 to the
  operator's answers of that day (relayed by fm-mgr), not built: a read's
  capability is its tool capability, a member of a connector and a family
  capability; `GET /api/v1/capabilities` gives each connector entry its
  `level` (`top`, `connector` or `tool`), `memberOf` and `members`
  (spelling amended 2026-12-01 to the contract's camelCase, _Approved
  2026-12-04 by ZK (slice 7 amendments: the `memberOf` spelling)._); a
  workspace policy entry keyed by a capability set (a top-level or connector
  capability) takes `exclude` and `admitted`; a held call
  whose `escalate` conditions the server cannot evaluate routes to the bundle
  of its strictest candidate, recorded in `capability_selection.candidates`
  (on a tie, the first `escalate` capability among the tied candidates, and
  the rule's own only when none is: operator, 2026-11-28 (relayed by
  fm-mgr));
  a held read-tier call runs with the connector's session credentials; and
  `POST /api/v1/sessions/{id}/connector-calls` takes the gateway's call-log
  records, at most once a minute, from the session's agent credential.
  Revised 2026-11-28 to the operator's answers of that day (relayed by
  fm-mgr), not built: every connector call's capability is a tool
  capability, a write's included, so a write-gated proposal's `capability`
  is the tool capability, for its tool, of the capability its rule selects,
  and `capability_selection.candidates` lists tool capabilities. See
  [Department-SaaS-Connectors.md → Capabilities and Grant Bundles for Connector Tool Calls](../Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls).

#### Register a session's connector record

`POST /api/v1/sessions/{id}/connector-record` is how a session's launcher
registers the session's connector record with the server that placed the
session, before the agent starts: the trust class, the third-party grant marker
and the frozen connector binding list that every approved call of the session is
planned from
([Department-SaaS-Connectors.md → The out-of-uid broker for connector hosts (M8)](../Department-SaaS-Connectors.md#the-out-of-uid-broker-for-connector-hosts-m8),
item 3, decision D6).

- **The registration token is the only credential.** When the server places a
  session, it mints one random registration token for that session, in the
  organization the session runs in, and hands it to the session's launcher over
  the launch secrets (an inherited descriptor, never the environment, the
  command line or a file). It keeps only the token's SHA-256. The request
  carries the token in its body, and nothing else authenticates it: the route
  reads no principal, so a REST credential, a UI credential or none is worth
  nothing here, and a session capability token (`AhSessionToken`) is refused
  with `403`, as on every route that is not a session route. The route is
  tenant-exempt; the record is written in the organization the token was
  minted for, and for the token's session only.
- **Body.**

  ```json
  {
    "registration_token": "ahsrt_…",
    "record": {
      "trust_class": "third-party-no-store",
      "third_party_grant": true,
      "frozen_bindings": [
        {
          "connector": "ledger",
          "service": "ledger",
          "credential": "ledger-write-key",
          "manifest_hosts": ["api.ledger.test"],
          "kind": "executor_credential"
        }
      ]
    }
  }
  ```

  `trust_class` is `trusted-local` or `third-party-no-store`; each binding's
  `kind` is `session_credential` or `executor_credential`. Unknown fields are
  refused.

- **Once, and never changed.** The token is spent by the request that presents
  it, whatever the outcome, and erased in the transaction that writes the
  record. A session has one record per organization, which nothing updates or
  deletes.
- **Answers.** `201` with an empty body: registered. `401`
  `invalid_registration_token`: the token is unknown, already spent, or was
  minted for another session; nothing is written. `409`
  `session_already_registered`: the session already has a record, which is
  unchanged. `400` `invalid_registration`: the body does not parse; nothing is
  spent. `404` on a multi-tenant server, which runs no approved connector
  calls. `500` `registration_failed`: the server could not record the
  registration. Every error body is `{"error": "<code>", "message": "…"}`.
- **The launcher.** `ah agent start` registers when it was handed a token,
  after any re-run of itself and before it starts any process of the session.
  Under a third-party grant (`AH_THIRD_PARTY_GRANT`) a launch that holds no
  token, which includes an `ah agent start` a person runs directly, is refused
  (`session_registration_token_missing`) before any side effect, and a launch
  whose registration fails, because the server is unreachable or refuses it,
  is refused (`session_registration_failed`) before the agent starts. Without a
  grant a launch without a token registers nothing, and a failed registration
  is logged and does not stop the launch.

#### Capability policy (APR-REQ7 to APR-REQ11)

Server capability: `capability-policy.effects` (HCC-REQ2). All additive
(HCC-REQ3). Behaviour:
[Interactive-Login-Requests.md](../Interactive-Login-Requests.md) APR-REQ7 to
APR-REQ11.

- `GET /api/v1/capability-policy[?workspace=<ws_ULID>]`: the organization's
  policy and the workspace's, in that order; each has `revision` and, for a
  workspace, `preset` and `effects` (`cap` for the organization). A workspace
  with no policy of its own is answered the tenant default, marked
  `inherited`. A person's only (`403` for an agent credential).
- `PUT /api/v1/capability-policy/{scope}[?workspace=]`: sets the fields the
  body names (`ceiling`, `defaults`, `profiles`, `templates`, `preset`,
  `effects`, `cap`) and keeps every other; an empty list clears that field.
  `If-Match` names the revision the change is based on; a stale one is `409`
  and nothing changes. A workspace's first write starts from the tenant default
  it used, at that default's revision. Needs the person credential and
  `org.change` in that workspace's org configuration; making a `spend` or
  `binding` capability `unattended` also needs the APR-REQ6 confirmation.
  `400` for an unknown key, limits no matched capability can take, limits on a
  read or local capability, or a `spend` capability left `unattended` without
  a per-step and a period cap (the message names the capability and the key).
- `PATCH /api/v1/capability-policy/{scope}[?workspace=]`: a JSON merge patch
  (`application/merge-patch+json`, RFC 7396), in which `null` removes an entry;
  otherwise as `PUT`.
- `POST /api/v1/capability-policy/{scope}/preview[?workspace=]`: a merge patch
  checked as a write is and not written: `{ change, confirmation, uncapped }`,
  the change as it would be audited (every effective change per capability,
  tier and context), `os` or `passkey` when saving needs the person's
  confirmation, and the unattended entries with no limits.
- `GET /api/v1/capability-policy/presets`: the six presets and their entries.
- `GET /api/v1/capabilities[?workspace=<ws_ULID>|default][&family=][&class=]`:
  the registry (name, family, class, bundle, refines, default cancel window,
  limit fields, tiers); with `workspace`, each operation's effect per context
  and its source.
- `GET /api/v1/sessions/{id}/capability-policy`: the session's effective
  policy (each operation's effect in the `session` context, its source and the
  revision; a `deny` spec of the session shows as `sessionDeny`), to the
  session's own agent credential (an SDK token of its task, or minted for that
  session) or a person. No budget, no other session's grant, no audit entry.
- `GET|POST /api/v1/capability-policy/workspace/pending-settlements[?workspace=]`:
  the pending requests the policy in force would settle, and whether the
  caller may approve each; `POST { "requestIds": [...] }` approves only the
  selected ones, each as the caller's own approval (`decision.kind = person`),
  with the category, spend envelope and per-request person confirmation an
  approval by hand needs. The WebUI's "settle the N pending requests" after a
  loosening. Both, and the preview, refuse an agent credential.

A step the policy denies is refused before any request exists: `403` with
problem type `capability-denied`, naming the capability and the key. An
approval request records who settled it (`decision.kind`: `person`, `grant`,
`policy`; a policy settlement adds `subject = policy:<id>@<revision>` and
`policy = { scope, workspace, revision, key, context, effect }`), serves
`settledBy` and, during a policy settlement's cancel window, `pendingPolicy`
(`runsAt`; `withdraw` cancels it, noted "cancelled in the cancel window").

#### Send Prompt to Existing Session

- `POST /api/v1/sessions/{id}/prompt`

Request:

```json
{
  "prompt": "rerun the failing checkout tests and paste the failure output",
  "from": { "kind": "collaborator", "on_behalf_of": "ah_user_01H…" }
}
```

Behavior:

- Commits the message to the session's durable delivery inbox and then routes it through the
  unified [`Session::deliver`](../Session-Lifecycle.md#unified-delivery) boundary. Delivery is
  **liveness-agnostic**: a running session is pushed (through its registered structured-prompt
  consumer when it has one, otherwise through the PTY that wraps its TUI), and a session that
  is not running is resumed and then consumes the queued message. The caller does not need to
  know which launcher started the session.
- A paused session is therefore **resumed**, not rejected.
- **A session as the sender** (approved 2026-12-09 by ZK, relayed by agent-upgrades; ANC-REQ7,
  [Agent-Notification-Channel.md](../Agent-Notification-Channel.md)). On a single-user server,
  this route and `POST /api/v1/sessions/{id}/messages` accept
  `Authorization: AhSessionToken <token>`: the capability token of a session this server
  launched (`AH_SESSION_TOKEN`). The server records the token's session as the sender
  (`fromSession`); the request cannot name it. That message is from another session, authenticated:
  - with an active notification channel at the recipient, it is delivered as a `session.messaged`
    element that carries its text inline, framed with the sender session's id, name and host from
    this server's record (ANC-REQ7); without one, it is typed as a turn whose first line is
    `[agent message from <session name> (<host>) via Agent Harbor, not typed by the operator]`;
  - a request with both the token and a body `from` is `400` (the token alone names the sender);
    so is one whose target is the sender itself. A token whose session has ended is `401`;
  - the target is any session of the same owner on this server: what the session's user could
    already reach. A multi-tenant server refuses the token on these routes (`401`), as before;
  - at most `rate_limit.session_messages_per_minute` (default 30) such messages per sender
    session and `rate_limit.session_messages_per_target_per_minute` (default 60) per target are
    taken (the server's settings). Beyond either the
    answer is `429` with `Retry-After`, and nothing is recorded: no operation exists, and a send
    after the wait is a new one. "Nothing is recorded" covers the refused message only: each
    authenticated message within the bounds takes a slot, including one whose delivery then fails
    and a retry with the same `operationId`, so the bounds err toward the target;
  - a message for a session this server relays (a fleet session, or a direct session through its
    origin) leaves this server, and the server that delivers it cannot authenticate the sender. So
    it is taken against the bounds here, and its text opens with the client claim tag naming the
    sender from this server's record (`[agent message from <session name> (<host>), as the sending
client says; not typed by the operator]`), never as an untagged operator turn.
  - A prompt presenting a credential that may not assert a sender kind is taken as the person it
    names, whatever its body or headers say, `x-ah-device-id` included. (A credential that may
    assert one, such as a channel bridge or the Manager's, keeps asserting it.) Its text may open
    with the tag a sending client added (`[agent message from <session name> (<host>), as the
sending client says; not typed by the operator]`, ANC-REQ7): that is part of the text, typed
    as written, and claims nothing to this server.
- **A direct session** (one a local daemon registered with this server, `PUT /api/v1/sessions/{id}/direct`) is
  delivered by its origin, not by this server, which holds no live connection to its agent. The
  server checks the body (`prompt` not empty, a well-formed `operationId`), the session and the
  caller's `from` as for any session, and then sends the request down the origin's reverse stream
  (`GET /api/v1/daemon-channel`, request kind `prompt`) with the caller's `operationId`, or one it
  generates so that a retry can name the same operation. It does not commit the message to its own
  inbox and does not apply the context limit: the origin does both, as for a prompt sent to it
  locally, and the message reaches this server's copy of the session through the origin's upload,
  like any other event. The server relays the origin's status and body unchanged, its refusals
  included (operator assignment, 2026-11-17; issue
  `issues/2026-11-02-ah-session-prompt-cannot-reach-a-placed-session-that-attach-reaches.org`).
  - The origin authorizes `from` again, as for a local caller that presents no credential: a
    non-privileged tenant identity. It does not trust the server's authorization, so an
    attribution that only a privileged caller of the server may assert (`manager`, `channel`
    or `agent` on behalf of another identity) is refused by the origin, and the refusal is relayed.
    A prompt without `from` is attributed as a local prompt on that machine is.
  - While no reverse stream of the origin is live the answer is `503`
    `{"code": "origin_unreachable", "operationId"}`, and nothing was sent.
  - _Approved 2026-12-09 by ZK (relayed by agent-upgrades): the async prompt route._ The server
    waits for the origin's answer at most 5 s. An answer in time is relayed as below. With none
    by then it answers `202 Accepted`
    `{"sessionId", "operationId", "relayed": true, "deliveryState": "relayed"}`, with no
    `accepted` and no `promptStatus`: the prompt was handed to the session's machine, which has
    not answered yet. That is neither a commit nor a refusal, and a slow origin is never a `503`.
  - The origin's answer, whenever it comes (within 15 minutes), is kept by this server against the
    `operationId`, in memory: the origin's journal stays the source of truth. It is published on
    the session's event stream (`GET /api/v1/sessions/{id}/events`) as the SSE event
    `prompt_delivery` `{"sessionId", "operationId", "status", "answer"}`, `answer` being the
    origin's response or refusal. Like `cache_warmth` it is never persisted or replayed. A retry
    with the same `operationId` is answered with the kept answer, without asking the origin again;
    before the answer came, a retry is relayed again, and the origin's journal delivers it at most
    once.
  - The origin's later progress follows on the same stream. When a prompt a server relayed to it
    gets further into the agent after the origin answered (a delivery still under way when it
    answered settles, or the agent starts the turn the prompt began, or retrieves a message its
    channel carried), the origin posts `POST /api/v1/daemon-channel/prompt-status`
    `{"sessionId", "operationId", "promptStatus"}` (`delivered` or `processed`) to that server,
    once per status, as the machine that registered the session. The server accepts it only from
    that machine (`403` otherwise, `400` for any other status) and publishes it as
    `prompt_delivery` `{"sessionId", "operationId", "status": 200, "promptStatus"}`. It also
    writes the status into the answer it keeps, so a retry reports how far the prompt got.
  - `503` `{"code": "origin_no_answer", "operationId"}` means the origin's stream dropped before it
    answered: the message may or may not have been delivered, and a retry with the same
    `operationId` is answered by the origin's journal. A stream that drops after the `202` is
    published as `prompt_delivery` `{"sessionId", "operationId", "status": 503, "code":
"origin_no_answer"}`. So a client tells a prompt delivered late (a `prompt_delivery` with the
    origin's answer) from one never answered (`origin_no_answer`, by answer or by event). A daemon
    that predates the `prompt` request kind ignores it: the caller is answered `202 relayed`, and
    no answer follows.
  - On a hub of several replicas (`AH_COORDINATION_MODE=db-claimed`;
    [Durable-Execution-State-and-HA.md § 10](../Durable-Execution-State-and-HA.md#10-hub-high-availability-on-postgresql)),
    the replica that holds the origin's reverse stream relays the prompt, whichever replica the
    caller reached. Another replica forwards the prompt to it and hands back what it answers
    unchanged: the origin's answer, the `202 relayed`, or the error. So a caller is answered
    alike on every replica, after at most the same 5 s wait. That replica keeps the late answer,
    and a retry through any replica is forwarded to it and answered with what it keeps; if it
    stops, what it kept goes with it, and the replica that holds the stream next relays the retry
    again, as a single server does after a restart, the origin's journal delivering it at most
    once. It
    publishes each `prompt_delivery` (the late answer, `origin_no_answer`, and a later
    `promptStatus`) on its own event streams of the session, and sends it to every peer whose
    node lease is live. A peer publishes a frame it is sent on its own event streams of that
    session only, and never sends it on. The sending runs after the local publication and never
    delays an answer. It is bounded per peer and never retried, so a slow or dead peer misses
    only its own copy. As on a single server, a `prompt_delivery` is never persisted or
    replayed, and a retry with the same `operationId` is how a client that missed one recovers.
  - `ah session prompt` prints `relayed (operation <id>)` for a `202`; with `--wait` it follows the
    session's event stream for the answer and reports it as if it had come at once, or says it
    did not come within `--wait-timeout` (300 s).
  - A success is relayed with the origin's status and body as they are, fields this server does
    not know included. A success whose body is not a JSON object is `503`
    `{"code": "origin_malformed_answer", "operationId"}`: the message may have been delivered, and
    the caller retries the same operation.
  - A session placed on an enrolled executor is not relayed yet: its enrollment channel has no
    prompt message, and the server answers `structured_prompt_unavailable` (same issue).
- _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ **A fleet session on a daemon** (a session
  of a connected server, `[servers.<name>]`, that the daemon serves on its merged session list)
  is delivered by that server. The daemon sends the request to the server's own
  `POST /api/v1/sessions/{id}/prompt` with the catalog entry's credential and relays the server's
  status and body. This is the same route as a priority change of a fleet session
  ([Inbox-Prioritization.md → A fleet's inbox through the local daemon](../Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon)).
  The daemon refuses an invalid body itself. It answers `503` when the server is not reachable.
- Rate limited per tenant/project (same bucket as `session/prompt` over ACP); bodies are capped at 16 KiB to align with recorder guardrails.

Participant attribution (`from`):

- **Optional.** When omitted, the message is attributed to the **authenticated caller** — the historical behavior, unchanged.
- When present, `from.kind` is one of `owner | collaborator | manager | channel | agent` and `from.on_behalf_of` (optional) names the AH user. The server **authorizes the claimed identity against the caller's credential**: a client cannot assert an identity the caller does not already hold or that a capability grant does not authorize. A [share](../Session-Sharing.md) **drive** token resolves to a `collaborator`; a **suggest** token is rejected here and routed to `POST /api/v1/sessions/{id}/suggestions`; a peer session's server-side call yields `agent`.
- The message is recorded with its `participant_id` and rendered to the agent with an attribution header/envelope — see [Multi-Participant Sessions](../Multi-Participant-Sessions.md#delivery-surface-cli-and-rest).

Compatibility:

- Legacy `message` (string) requests remain supported as an alias for `prompt`.
- Requests without `from` are unchanged; the field is purely additive.

Responses:

- `200 OK` with the durable delivery outcome:

```json
{
  "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "accepted": true,
  "operationId": "sdo-01HVZ6...",
  "deliveryState": "delivered"
}
```

- `operationId` is the stable journal identity of the delivery. It is absent only when no
  operation was created at all (for example, a context-limit rejection). A caller may supply
  it in the request to make a retry idempotent.
- `deliveryState` is the durable operation's honest current state: `pending`, `claimed`,
  `delivered`, `rejected`, `uncertain` or `reconciled`.
- `accepted` is `true` for `pending`, `claimed`, `acknowledged` and `delivered` — the message
  is committed and either delivered or still owned by a materializer that will deliver it.
- `promptStatus` (amendment approved 2026-12-08 by ZK, relayed by agent-upgrades) says how far the
  message got into the agent, separately from the durable state:
  - `accepted`: committed, with no evidence yet that the agent received it. This covers a
    message still queued, one in flight, one written to the terminal of a recorder that
    predates boundary delivery, and one the recorder submitted at the prompt boundary without
    being able to read the agent's composer: in both, nothing confirms the submit.
  - `delivered`: the agent received it as a turn of its own. Either a structured consumer
    acknowledged it, or the session's recorder submitted it at the prompt boundary and saw the
    composer empty or a turn start
    ([Session-Lifecycle.md § Unified Delivery](../Session-Lifecycle.md#unified-delivery)).
  - `processed`: the agent started the turn the message submitted, as its recorder observed.

  It is absent when `accepted` is `false`. A response usually says `delivered`, because the
  recorder reports the turn start after the submit. A retry with the same `operationId`
  answers the settled operation, and then says `processed` once the turn has started.
  `ah session prompt` prints it on success (`accepted` when the server predates the field).

- `turn` is present once the operation started an agent turn: `{state, endedAt?, failureReason?}`,
  where `state` is `running`, `completed`, `failed`, `cancelled` or `unknown`. It is the outcome of that turn
  and of no other, so a caller reads the result of its own prompt by its `operationId`, also when
  several clients prompt one session. [Read One Delivery](#read-one-delivery) carries it too. It
  needs the session's recorder or structured consumer to report the end of a turn against the
  operation; where none can, `turn` is absent (a detail added here). `unknown` is final: the turn
  started, and its outcome can no longer be determined, for example because the recorder was lost
  while it ran. `failureReason` then says why, and a caller treats it neither as `completed` nor as
  `failed`. _Design choice, 2026-12-21._ ☐ Not yet built.

- When `accepted` is `false` the body carries a `stopReason`, one of
  `structured_prompt_unavailable` (no transport could reach the session),
  `delivery_rejected` (a registered consumer explicitly refused the frame),
  `delivery_uncertain` (the outcome is ambiguous and awaits reconciliation),
  `delivery_reconciled`, or `context_limit`.
- `stopDetail`, when present beside a `stopReason`, is the human-readable cause the
  server knows of: why no transport could reach the session, or the error the durable
  operation recorded. `stopReason` is the stable code to branch on; `stopDetail` is
  for the reader deciding what to do next, and its wording is not a contract.
- `originQueued: true` (a direct session only) says the session's origin is still
  delivering the prompt: it answers a relayed prompt within its answer budget (10 s;
  past this server's 5 s wait the answer arrives as `prompt_delivery`), and past it answers `accepted: false`,
  `stopReason: delivery_uncertain`, `deliveryState: pending` and the `operationId`
  while the delivery goes on. A retry with that `operationId` gets the settled outcome
  (delivered, or the refusal); a retry while it is still being delivered gets the same
  answer and starts no second delivery. A daemon stopped after answering that a relayed
  prompt is still being delivered, and before that delivery settled, leaves what its
  delivery journal holds: a prompt the journal did not hold yet is delivered by the
  sender's next retry with the same operationId; one it held as pending or claimed is
  delivered when the session's structured consumer next registers, or by that retry once
  its claim expired (a PTY-only session only by the retry); one in flight stays uncertain
  until an operator reconciles it. No test covers a stop between the journal's enqueue and
  its transport: the journal has no hook there.
- `429` `{"code": "origin_busy", "retryAfterSeconds"}` with `Retry-After` (a direct
  session only): the session's origin is delivering as many relayed prompts as it takes
  (64 at once); nothing was sent, and a retry after that time is safe.

- `4xx` Problem+JSON on validation/auth errors as per convention.

Notes:

- `delivered` means the message reached the transport the session offered. Over a
  structured-prompt consumer that is an acknowledged new agent turn; over the terminal it
  means the bytes were written to the PTY, which cannot report whether the agent consumed
  them. See [Session-Lifecycle § Unified Delivery](../Session-Lifecycle.md#unified-delivery).
- This endpoint is transport-parity with ACP `session/prompt`; IDE/TUI clients can use REST when ACP is unavailable.
- Binary payloads are not supported; attach files via existing workspace/upload APIs and reference them from the text prompt.

_Proposed amendment 2026-12-02 (Notes 743, 757, 764; finding (2) of a
client's session-driving findings): a follow-up prompt to a session whose
turn has ended._ A session created through `POST /api/v1/tasks` runs its
agent for one turn (the one-turn launcher), so a later prompt resumes it.
That failed in two ways. Its outcome was `accepted: false` with
`stopReason: delivery_uncertain`, though nothing was uncertain:

- **A finished launch still listed as running.** After the launcher exits,
  the executor keeps the launch listed until a sweep that runs once a
  second removes it, and the session already reads its end. A prompt in
  that window was refused as "already running". From now on a resume waits
  for a finished launch to be removed, for at most 10 s, and only a launch
  that still runs refuses it.
- **A generic ACP agent cannot be resumed.** The resume rebuilds the
  agent's own session file from the recording, which only the agents with
  a known session format have (`Unsupported agent type: Unknown("acp")`).
  From now on, a session whose agent is a generic ACP agent is resumed with
  ACP `session/load` of the agent's own session id, when the agent
  advertised `loadSession` when the session started. The session records
  both facts then. Otherwise the prompt is refused with
  `stopReason: resume_unsupported`, and a `stopDetail` naming the agent and
  the reason. It is never `delivery_uncertain`, which is kept for outcomes
  that really are unknown.

#### Append a Notification to a Session's Channel

- `POST /api/v1/sessions/{id}/notifications`

The operator's own tools use this route to put one line on a session's
notification channel ([Agent-Notification-Channel.md](../Agent-Notification-Channel.md)
ANC-REQ8). It never opens a turn. `ah session notify` sends it.

Request:

```json
{
  "kind": "fleet_ask.answered",
  "summary": "The operator answered q-20261217-01",
  "follow_up": "fleet-ask show q-20261217-01",
  "payload": { "question": "q-20261217-01" },
  "source": "fleet-ask",
  "idempotency_key": "q-20261217-01:answer:1"
}
```

`kind` and `summary` are required. `follow_up`, `payload`, `source` and
`idempotency_key` are optional.

Behavior:

- Takes the operator credential the prompt route takes. An agent's
  credential (`AhSessionToken`, an SDK token) is refused with 403.
- Appends one event to the session's queue and does nothing else: it does
  not commit to the delivery inbox, does not fork, does not snapshot, and
  does not wait on the session's delivery lock. A session whose delivery is
  `delivery_uncertain` still receives the event.
- `kind` must be one of `fleet_ask.answered`, `fleet_ask.commented` or
  `fleet_ask.triage`. A valid kind outside that list is 422 `not_admitted`, and
  a malformed or empty kind is 400.
- `summary` and `follow_up` are stored as one line of at most 500 characters.
  An empty `summary` is 400. The event is `trust: external`, with
  `source: operator_tool:<source>`.
- `payload` (at most 4096 bytes serialized) is checked and echoed, but it is
  neither stored nor streamed.
- `idempotency_key` becomes the event's `correlation_id` (`notify:<key>`). A
  repeat of a key whose event is still live answers `200` with that event and
  appends nothing.
- A session this server does not hold is 404. A fleet session is not relayed.

Response `201 Created` (`200 OK` on a replay):

```json
{
  "event_id": 7,
  "session_id": "01JF…",
  "kind": "fleet_ask.answered",
  "reader_present": true,
  "replayed": false,
  "payload": { "question": "q-20261217-01" }
}
```

`reader_present` reports whether the session's own `ah agent notifications`
holds a fresh presence heartbeat (`session_has_active_channel`).

#### Read One Delivery

- `GET /api/v1/sessions/{id}/delivery-operations/{operation_id}[?retrievedBy=<session id>]`

Returns one durable delivery addressed to the session, by its stable operation id:

```json
{
  "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
  "operationId": "0f3b1f4e-…",
  "state": "delivered",
  "sourceKind": "direct",
  "sender": "manager",
  "message": "[from: Manager]\nStop the review and fix the failing migration first.",
  "promptStatus": "delivered"
}
```

- `sender` is read from the operation's recorded identity: `manager`, `human`, `system`
  (Agent Harbor or a peer agent) or `unknown`. `message` is the sender's text, not Agent
  Harbor's, and a client presenting it to an agent labels it as such.
- This is the read-back of the agent notification channel's `manager.corrected` and
  `session.messaged` pointers
  ([Agent-Notification-Channel.md § 3](../Agent-Notification-Channel.md#3-messages-addressed-to-this-agent)),
  which name the operation id and never the message; `ah session delivery` is the CLI.
- `promptStatus` (**proposed amendment, 2026-12-08**) is how far the message got into
  the agent, as on the prompt response. For a message delivered on the session's
  notification channel (ANC-REQ7) it is `accepted` until a reader that writes into the
  agent (its own `ah agent notifications`, the hook, the Active Proxy note, TUI
  injection) has passed the `session.messaged` pointer, then `delivered`, and
  `processed` once the session read the message here.
- `retrievedBy` (**proposed amendment, 2026-12-08**) names the session reading. When it
  names the session the message was addressed to, the read is recorded as that session's
  retrieval of a message its channel carried, which makes it `processed`. It is a read
  receipt, best-effort and not an authority: the reader names itself (`ah session
delivery` sends its `AH_SESSION_ID` when it runs inside the addressed session), and a
  read that names any other session, or none, is recorded nowhere.
- `404` when the session is not the caller's, or the operation does not belong to that
  session — the two are indistinguishable on purpose. `400` for a malformed operation id;
  `501` when the server has no durable inbox.

**Class-3 pointers.** When the durable inbox finalizes a delivery that is an answer to a
parked feedback request, or a correction from the Manager Agent, the server appends a
`feedback.responded` / `manager.corrected` pointer event to the recipient session's
notification queue (the queue `ah agent notifications` streams). Every finalization path —
the live push, the queued materializer, the Manager's answer sink, reconciliation and
the startup recovery sweep — converges on the one projection step that publishes it, keyed
by the request so a replay refreshes the same entry rather than adding one.

<a id="session-supervision-events"></a>

#### Logs and Events

- `GET /api/v1/sessions/{id}/logs?tail=1000` → historical logs: the session's `log` entries and, for a session run under a terminal, its terminal output rendered from its `recording.ahr` (one `info` entry per non-blank rendered line, stamped with when the line was first painted), merged in time order. An interactive agent writes no `log` entry of its own — it talks to its user through its terminal only — so for it the terminal output is the log.
- `GET /api/v1/sessions/{id}/participants` → the live roster and presence ([Session-Sharing.md § Roster, presence, and authority](../Session-Sharing.md#roster-presence-and-authority)): `{"session_id", "participants": [<RosterEntry>], "attachments": [{"attachment_id", "role": "viewer" | "driver", "relayed", "launch_terminal", "connected_at"}]}`. `participants` is folded from the recorded participant events and always holds the Owner (an active `owner` entry when none was recorded). `attachments` lists the terminals attached to the session right now — read-only ones as `viewer`, read-write ones as `driver`; `launch_terminal` marks the terminal a foreground launch runs in, `relayed` one a server relays from the session's machine — and is never recorded. A direct session's answer is its origin's, asked over the daemon reverse stream (`participants` request), `503 origin_unreachable` while it cannot be reached.
- `GET /api/v1/sessions/{id}/events` (SSE) → live status, logs, and milestones.
  - **Resume by id.** Every `session` frame carries an `id`. Resume with the
    `Last-Event-ID` header, or `?after=<id>` / `?from=<id>` (the query wins, even
    malformed; `0` or a malformed id starts from the first event): the stream
    sends exactly the events after that id, in the session's order, then live
    ones, with no gap and no duplicate. Ids are **opaque**: ordered, and stable
    for a session, but a client only echoes the last one it holds. They are
    written `"<seq>"` or `"<seq>.<sub>"` (HHP-M4: on a direct session the hub's own
    events are numbered after the uploaded event they follow). A session that
    still has its in-memory topic is served the recent past from memory; older
    history is read once. An id the session never had (another hub's, or one
    from before this numbering) replays the session from its start.
  - **`lagged`.** A follower that falls behind the session's live stream is sent
    an event of type `lagged` with data `{"after": "<id>"}` (`null` when it held
    nothing yet), the last id the stream passed in the session's order; the
    stream then resumes after it, from memory or from history. A client needs no
    action; one that keeps derived state may treat it as "events after `after`
    follow".
  - **`?kinds=<type>,<type>,…`** keeps only the events of those wire types (the
    `type` field: `llm_usage`, `status`, `log`, …), on history, live events and
    the remote proxy's usage records alike, before they are encoded. An unknown
    type is `400`, naming the valid ones. A filtered stream's ids are still the
    session's: its `Last-Event-ID` resumes strictly after that event in the
    session's order, so a reconnect replays nothing the filter passed over and
    loses no event it keeps, also after a `lagged` resume. A usage feed that
    keeps only usage records reconnects with
    `?kinds=llm_usage` and `Last-Event-ID` and costs only the records it missed
    (ah-redundancy-audit R4).
- `GET /api/v1/sessions/{id}/events?type=thought,file_edit&page=1&perPage=50` → paginated historical events with filtering.
- `GET /api/v1/sessions/{id}/events?since=2025-01-01T12:00:00Z&until=2025-01-01T13:00:00Z` → events within time range.

Event payload (SSE `data:` line):

```json
{
  "type": "log",
  "level": "info",
  "message": "Running tests...",
  "tool_execution_id": "tool_exec_01H...",
  "ts": "2025-01-01T12:00:00Z"
}
```

Additional event types for agent activity:

```json
{
  "type": "thought",
  "thought": "Analyzing the codebase structure to understand the authentication flow",
  "reasoning": "Need to understand current auth implementation before making changes",
  "ts": "2025-01-01T12:00:00Z"
}
```

```json
{
  "type": "tool_use",
  "tool_name": "search_codebase",
  "tool_args": { "query": "authentication", "include_pattern": "*.ts" },
  "tool_execution_id": "tool_exec_01H...",
  "status": "started",
  "ts": "2025-01-01T12:00:05Z"
}
```

```json
{
  "type": "tool_result",
  "tool_name": "search_codebase",
  "tool_output": "Found 42 matches in 12 files",
  "tool_execution_id": "tool_exec_01H...",
  "status": "completed",
  "ts": "2025-01-01T12:00:08Z"
}
```

A shell tool call's `tool_result` may also carry `exit_code`, `output_metrics` and
`pipeline_stages`. `pipeline_stages` is one element per stage of the pipeline the command ran
(`{ "command", "exit_code"?, "output_bytes", "skipped", "input_bytes"?, "signal"? }`, byte counts
in bytes), filled by the command tracer and present only when every stage was measured; it is
absent, never zeros, otherwise. It is served the same on the SSE stream and in both history
endpoints. Producer, shape and absence rules:
[Command-Execution-Tracing.md CET-REQ2 – CET-REQ7](../Command-Execution-Tracing.md#pipeline-byte-counts)
(☐ proposed, 2026-11-24: no production code fills the field yet).

```json
{
  "type": "tool_result",
  "tool_name": "Bash",
  "tool_output": "3\n",
  "tool_execution_id": "toolu_01H...",
  "status": "completed",
  "exit_code": 0,
  "pipeline_stages": [
    { "command": "head", "exit_code": 0, "output_bytes": 10, "skipped": false },
    { "command": "tr", "exit_code": 0, "output_bytes": 10, "skipped": false, "input_bytes": 10 },
    { "command": "wc", "exit_code": 0, "output_bytes": 3, "skipped": false, "input_bytes": 10 }
  ],
  "ts": "2025-01-01T12:00:09Z"
}
```

```json
{
  "type": "file_edit",
  "file_path": "src/auth.ts",
  "lines_added": 5,
  "lines_removed": 2,
  "description": "Enhanced error handling in authenticate function",
  "ts": "2025-01-01T12:05:00Z"
}
```

```json
{
  "type": "diff",
  "tool_execution_id": "tool_exec_01H...",
  "path": "/workspace/src/auth.ts",
  "oldText": "fn foo() {\n  println!(\"old\");\n}",
  "newText": "fn foo() {\n  println!(\"new\");\n}",
  "ts": "2025-01-01T12:05:01Z"
}
```

`diff` events are emitted automatically whenever the passthrough recorder detects a completed file write: Harbor takes a snapshot, computes the diff against the previous snapshot for the touched file, and streams the diff over SSE (and ACP). Clients can render these diffs immediately without re-fetching files. For very large files, Harbor may send truncated diffs along with a hint to fetch the full diff via `GET /api/v1/sessions/{id}/diff/{file}`.

**Workspace Lifecycle Events:**

```json
{
  "type": "workspace",
  "status": "provisioning",
  "workingCopyMode": "overlay",
  "provider": "agentharborfs",
  "ts": "2025-01-01T12:00:00Z"
}
```

```json
{
  "type": "workspace",
  "status": "ready",
  "mountPath": "/tmp/ah-workspace-01HVZ6K9T1...",
  "workingCopyMode": "overlay",
  "provider": "agentharborfs",
  "ts": "2025-01-01T12:00:05Z"
}
```

```json
{
  "type": "workspace",
  "status": "error",
  "workingCopyMode": "overlay",
  "provider": "agentharborfs",
  "error": "AgentHarborFS daemon not running",
  "ts": "2025-01-01T12:00:05Z"
}
```

**Design Rationale for Async Workspace Provisioning:**

Workspace provisioning is performed asynchronously for several important reasons:

1. **Time-Consuming Operations**: Workspace provisioning can involve time-consuming operations such as:
   - Creating ZFS/Btrfs filesystem snapshots
   - Setting up OverlayFS mounts via AgentHarborFS daemon
   - Cloning git worktrees
   - Provisioning devcontainers

2. **HTTP Timeout Constraints**: These operations may exceed typical HTTP infrastructure timeouts (e.g., load balancers, proxies, and client libraries often timeout after 30-60 seconds). Making the task creation endpoint wait for provisioning could cause spurious failures.

3. **Progressive Status Updates**: By emitting workspace lifecycle events via SSE, clients receive real-time visibility into provisioning progress and can display appropriate UI feedback.

**Client Integration Pattern:**

Clients that need to wait for workspace provisioning to complete should:

1. Subscribe to the session's SSE event stream (`GET /api/v1/sessions/{id}/events`)
2. Wait for a `workspace` event with `status: "ready"` before performing workspace-dependent operations
3. Handle `status: "error"` events gracefully with appropriate error messages

The `mountPath` field in the `ready` event provides the actual filesystem path where the isolated workspace is mounted, which may differ from the source repository path depending on the `workingCopyMode` used.

**Large diff truncation rules**

- A diff is considered “large” when either payload exceeds **64 KiB** or contains more than **2,000 lines**. This keeps SSE payloads efficient while still surfacing actionable information.
- When truncation is required, the SSE event uses the following structure:

```json
{
  "type": "diff",
  "tool_execution_id": "tool_exec_01H...",
  "path": "/workspace/src/bigfile.rs",
  "oldTextHead": "<first 200 lines>",
  "oldTextTail": "<last 50 lines>",
  "newTextHead": "<first 200 lines>",
  "newTextTail": "<last 50 lines>",
  "truncated": true,
  "fullDiffUrl": "/api/v1/sessions/01HV.../diff/src/bigfile.rs",
  "ts": "2025-01-01T12:05:01Z"
}
```

- `oldTextHead` / `newTextHead` contain the first 200 lines (clamped to the 64 KiB limit).
- `oldTextTail` / `newTextTail` contain the last 50 lines.
- `truncated: true` indicates the payload is partial.
- `fullDiffUrl` points to the REST endpoint where the complete diff can be retrieved (clients should honor auth headers when requesting it).
- When the diff fits under the thresholds, the traditional `oldText` / `newText` fields are used and `truncated` is omitted.

**Tool Execution ID (`tool_execution_id`)**: A unique identifier assigned to each tool execution, used to correlate `tool_use`, `tool_result`, and related `log` events when multiple tools are running concurrently. This field is optional for `log` events (set to `null` when the log is not associated with a specific tool execution).

**LLM Request Events** (when `--capture-all-llm-requests` is enabled):

```json
{
  "type": "llm_request",
  "model": "claude-opus-4-20250514",
  "messageCount": 12,
  "responseSummary": "I'll create the file as requested.",
  "hasToolCalls": true,
  "inputTokens": 1500,
  "outputTokens": 300,
  "isSessionTied": true,
  "timestamp": 1714300000000
}
```

- `isSessionTied`: `true` for requests that are part of the conversation flow (contain tool results, match the main system prompt). `false` for auxiliary requests (summarization, context compression, title generation) that don't produce session file entries.

**Usage records** (`specs/LLM-Request-Capture.md` LRC-REQ1): one per LLM request the
session made, whichever proxy served it, with no request or response body
(`ah_rest_api_contract::SessionLlmUsageEvent`):

```json
{
  "type": "llm_usage",
  "requestId": "req_011CV...",
  "role": "main",
  "model": "claude-sonnet-4-5-20250929",
  "usage": { "input_tokens": 3, "cache_read_input_tokens": 21054, "output_tokens": 287 },
  "estimated": false,
  "source": "remote-proxy",
  "account": "work",
  "windowHeaders": { "anthropic-ratelimit-unified-5h-utilization": "0.12" },
  "sessionId": "ses-...",
  "providerHost": "api.anthropic.com",
  "startedAtMs": 1762500000000,
  "completedAtMs": 1762500004200,
  "contextWindowTokens": 1000000,
  "timestamp": 1762500004
}
```

- `role`: `main`, `subagent`, `compaction` or `auxiliary`; a reader treats any other
  value as `auxiliary`.
- `source`: `local-proxy` (the device's own capture), `remote-proxy` (the remote
  proxy, forwarded by the hub) or `transcript` (the agent's transcript, the fallback;
  figures built on such records are partial). `gap` is not a record but a marker
  from the hub: records may have been lost on the way to this reader. It carries
  no `requestId` and no `usage`, counts no request, and marks the figures partial.
- `estimated`: the response stream was cut before its final usage.
- `contextWindowTokens` (optional): the context window the request ran with, as
  the holder of the request decided it (1,000,000 when the request asked for the
  1M window, else the model's catalog window, absent when unknown). A reader
  measures occupancy against it when present
  ([LLM-Request-Capture.md LRC-REQ1](../LLM-Request-Capture.md#lrc-req1)).
- `seq` and `captureSessionId` (optional, on the remote proxy's records of the
  owner stream): the record's number within the capture session it was produced
  under, from 1, as the proxy posted it (`POST /api/v1/llm-proxy/usage`). A
  number past the next one expected means records were lost before the hub
  forwarded them; a repeated number with the same `requestId` is the same record
  again. Absent from a proxy that does not number its records
  ([LLM-Request-Capture.md LRC-REQ1](../LLM-Request-Capture.md#lrc-req1),
  "Record numbers").
- Readers count each `requestId` once.
- On a session's owner stream (not `?view=shared`), the hub also sends the usage
  records its remote proxy posted (`POST /api/v1/llm-proxy/usage`) as they arrive,
  as `session` frames without an `id`, so `Last-Event-ID` keeps naming the timeline
  cursor; a reconnecting client gets the hub's in-memory backlog of them again, and
  a client that fell behind gets a `gap` marker and the backlog again. A session the
  hub holds no row for is served these records alone, and only to the user its
  records are bound to (`POST /api/v1/llm-proxy/usage`); another caller gets `404`.
  A session with a row is served under its ordinary team and ownership rules, and
  only with the records of its launcher on record. Each stream is pinned to the
  owner it was opened for, live and in any backlog it is sent again: when that
  owner's binding goes (its quota, its expiry, or the launcher's takeover), the stream gets a `gap` marker
  and never another owner's records, and a stream of a session with no row then
  ends. A
  stream that would end with the session's history (no live tail and no recording
  to follow) follows them only when a proxy bound the session, and otherwise ends
  as before.

**Sub-Agent Events** (when an agent uses the `Task` tool or similar sub-agent dispatch):

```json
{
  "type": "sub_agent",
  "subAgentId": "toolu_abc123",
  "parentSessionId": "sess-main-001",
  "innerEvent": {
    "type": "thought",
    "thought": "Sub-agent analyzing the code...",
    "ts": "2025-01-01T12:05:00Z"
  },
  "timestamp": 1714300000000
}
```

Sub-agent events recursively wrap inner `SessionEvent` objects. The `subAgentId` is the `tool_use_id` of the `Task` call that spawned the sub-agent. Multiple parallel sub-agents each have unique IDs.

**Commands handed to a person** (ICH1 D0; built; agreed 2026-12-04 between the
ask-user lane and the inbox lane, tmux-ah-buttons): the session's recorder
records one event when the agent hands a taken-over command to a person
(`ah agent ask-user`), and one when the command is no longer with the person
([Agent-Anti-Halting.md § Handing a command to a person](../Agent-Anti-Halting.md#handing-a-command-to-a-person);
`ah_rest_api_contract::SessionCommandHandedToPersonEvent`,
`SessionCommandReturnedEvent`). They are recorded and uploaded like the
session's other events, and the inbox folds them into its
`interactive_command` item ([§ Inbox](#inbox)).

```json
{
  "type": "command_handed_to_person",
  "command": {
    "id": "cmd-7",
    "commandLine": "sudo apt upgrade",
    "classification": "interactive",
    "reason": "needs the sudo password",
    "lastOutput": ["[sudo] password for dev:"],
    "pty": "/api/v1/sessions/ses-1/commands/cmd-7/pty"
  },
  "ts": 1764800000123
}
```

```json
{
  "type": "command_returned",
  "commandId": "cmd-7",
  "outcome": "exited",
  "exitStatus": 0,
  "lastOutput": ["accepted"],
  "ts": 1764800005000
}
```

- `ts` is Unix milliseconds. On `command_handed_to_person` it is the
  item's `enteredAt`, and the item id is `<sessionId>@<ts>`, or the next free
  millisecond when the session's own wait or another of its items already
  holds that one ([§ Inbox](#inbox)). One session's hand-overs never share a
  millisecond, so two items of a session never share an id.
- `command.classification` is the hang classification of the takeover. It is
  empty when the recorder recorded none. `command.reason` is the agent's
  `--reason`. When the agent ran `ask-user` without one, it is the command's
  last output line, and "The agent asked for a person" when the command
  printed nothing. "The agent did not hand it over" is the reason of a
  command routed to a person with no agent acting on it (ICH1 D3, not built).
- `lastOutput` is an array of strings: the last non-empty screen lines, at
  most 10, top to bottom. The process printed them, so they are data, not
  instructions.
- `command.pty` is a string path, `/api/v1/sessions/{sid}/commands/{cmdId}/pty`,
  each id one percent-encoded path segment: the command's PTY stream, built
  with the item's actions (ICH1 D6,
  [§ Commands Handed to a Person](#commands-handed-to-a-person)).
- `outcome` is `exited` (the command ended by itself), `handed_back` (a person
  handed it back to the agent, and it runs on) or `killed` (Agent Harbor
  terminated it: `kill`, removal, session end). `exitStatus` is present only
  with `exited`, and only when the recorder knows the status: the exit code the
  command's keeper reaped. It is unsigned, as Windows reports exit codes. A
  command killed by a signal (the person pressed Ctrl-C) is `exited` without
  `exitStatus`; the agent's `command.returned` line on `ah agent notifications`
  names the signal.
- Each `command_handed_to_person` is followed for the same command by exactly
  one `command_returned`, also when the session ends with the command still
  with a person (`killed`). A command handed over again after a hand-back gets a
  new `command_handed_to_person`, with a new `ts`.

Query parameters for events endpoint:

- `type`: Filter by event types (comma-separated: `thought,tool_use,file_edit,log,status,llm_request,sub_agent`)
- `level`: Filter by log level (`debug`, `info`, `warn`, `error`)
- `since`, `until`: Time range filtering (ISO 8601 timestamps)
- `page`, `perPage`: Pagination (default: 50, max: 200)
- `sort`: Sort order (`asc`, `desc`) (default: desc for newest first)

#### Session Lifecycle Feed (Federated-Remote-Daemon M2)

- `GET /api/v1/session-lifecycle/events[?after=<cursor>]` (SSE) → every lifecycle change of the sessions the caller may list (same authentication and tenant/team scoping as `GET /api/v1/sessions`). A local daemon follows it per connected server to keep its index of remote sessions (`specs/Remote-Mode.md` §3.2). The WebUI sidebar follows it too, instead of polling `GET /api/v1/sessions`: it reads the list once on show and on `resync` and applies each frame to its rows, and polls slowly only while the feed is unavailable; one browser tab holds the stream and relays it to the others (OBS-M16; [WebUI-PRD.md → WHOME-REQ2](../WebUI-PRD.md#whome-req2-the-left-sidebar-is-a-tree-conversations-then-active-branches)).

Frames:

- `event: lifecycle`, `id: <epoch>-<seq>`, `data`: `{"kind": "session_created" | "session_status_changed" | "session_completed" | "session_removed", "sessionId", "status", "previousStatus"?, "agent"?, "repo"?, "createdAt"?, "updatedAt"?, "endedAt"?, "executor"?, "at"}`. `session_completed` covers every terminal status; `status` says which. `executor` is the enrolled executor the session ran on when the change was recorded (the `executorId` of `GET /api/v1/sessions/{id}/info`: its executor route, else the executor its placement assigned it to), absent for a server-resident or not yet placed session and for `session_removed`. It is fixed when the change is recorded, not looked up per frame (Hub Hot-Path Performance L9). When an active session's executor changes (it is placed or routed after it was created), the server records a `session_status_changed` with `previousStatus` equal to `status` and the new `executor`, so a follower learns where the session runs now. A follower treats it as an update of the session, not as a change of its status. An ended session's executor change is not recorded. A rename of an active session (`PATCH /api/v1/sessions/{id}` with `name`, or a registration whose name the server follows, `specs/Session-Handles.md` SH-REQ8) is recorded the same way: a `session_status_changed` with `previousStatus` equal to `status` and the new `handle`, so a follower's session list (the WebUI sidebar, WSID-REQ1) shows the new name without reading the session again. A frame without `handle` leaves the follower's handle as it was.
- `event: resync`, `data`: `{"cursor", "reason": "no_cursor" | "invalid_cursor" | "unknown_epoch" | "cursor_expired" | "lagged"}` — sent first when the cursor cannot be replayed (none, malformed, from before a server restart, older than the server's window of 4096 changes). The client rebuilds its view from `GET /api/v1/sessions` and keeps reading: the stream continues with the changes after `cursor`.
- `event: caught_up`, `data`: `{"cursor", "replayed"}` — after the replay that follows a valid cursor; later frames are live.

The cursor can also be passed as `?from=` or the `Last-Event-ID` header (the query wins). A server whose session store keeps no journal answers `501`.

_Amendment (FES-M0 for FES-M2, ✓ approved by the operator, 2026-11-26):_ direct
sessions (`PUT /sessions/{id}/direct`) appear on this feed like any other:
`session_created` on first registration, `session_status_changed` /
`session_completed` when a re-registration changes the status, and
`session_removed` when the session is deleted; nothing is written into the
origin's recording. Every `lifecycle` frame, and every row of
`GET /api/v1/sessions`, carries `originFrontEnd` (`cli`, `ah-lite`, `webui`,
`tui`, `manager`, an extension's front-end id, or `unknown` for sessions
recorded before the field). See
[Session-Lifecycle.md § Every Session on the Lifecycle Feed](../Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0)
(FES-REQ9, FES-REQ10).

_Amendment (FES-M2, proposed 2026-11-26, awaiting the operator's approval):_
the request that creates a session names its origin: `originFrontEnd`
(optional string, the same values) on `POST /api/v1/tasks`, `POST
/api/v1/sessions` and `PUT /api/v1/sessions/{id}/direct`. A malformed value is
refused. Absent, the session records the origin of its `parentSessionId`, else
`unknown`; a direct session keeps the one its first registration named.
`originFrontEnd` is always present on a `lifecycle` frame and on a session
object, `session_removed` included; a client reading a server that predates it
treats a missing field as `unknown`.

_Amendment (FES-M2, proposed by the FES-M2 driver 2026-11-27, awaiting the
operator's approval; serves the operator direction of 2026-11-27 that the
local daemon be properly federated):_

- **`host`.** A `lifecycle` frame carries `host` (optional string): the
  machine the session runs on, as its `workspace.host` names it. That is the
  host a direct registration names, or, on the workstation's daemon, the
  daemon's own device name for a session it runs. It is absent when the
  server does not know it. A daemon keeps it in its index of remote
  sessions, and lists a fleet session with that host, falling back to the
  server's catalog name only when the server named none.
- **Display fields.** A `lifecycle` frame also carries `title`, `description`,
  `handle`, `branch` and `withheld`, each absent when empty, so a federated
  daemon lists a fleet session as its server shows it rather than as a host
  and an id. The title is the prompt's first non-empty line, at most 160
  characters, cut with `…`, and absent when the prompt is withheld. The
  daemon keeps each field in its index until a later frame names a new one.
  It lists a fleet session with them: its `task.prompt` is the title,
  `vcs.branch` the branch, and its `withheld` the server's (the Note 437
  finding, in the daemon federation issue).
- **Fleet sessions on the daemon's feed.** The daemon's own feed carries the
  sessions of its fleet index, as
  [Session-Lifecycle.md § Every Session on the Lifecycle Feed](../Session-Lifecycle.md#every-session-on-the-lifecycle-feed-fes-m0)
  ("Through the local daemon") describes.
- **Lookup fallback.** On the daemon, `GET /api/v1/sessions/{id}` of an id
  that neither it nor its fleet index holds asks each online connected
  server in turn, by name, waiting 5 s for each. The first server that
  answers the session is taken to hold it, and the daemon answers with that
  server's view plus the server's `agentHarbor.server` label. When no server
  answers, the daemon answers `404`.

#### Session Recording Upstream (M10)

Lets a recording-producing process stream Agent Harbor Recording
(AHR) frames to the server in batches as it records — see
[AHR-Event-Fusion](../AHR-Event-Fusion.md) for the recording format.
Used to persist `events.ahr` server-side so it survives producer
restarts and can be reconstructed after network loss.

Two recognized producers post to this endpoint and the server handles
them identically:

- The **leader agent** in a multi-OS task uploading frames to a
  central `ah serve` deployment (the original M10 use case).
- The **in-executor `ah` process** of any session whose recorder
  runs on a different machine from the server (including local
  Tart/Lima/QEMU VMs spawned by a developer's own daemon, and all
  Cloud-VM-Adapters executors). The wire transport is the
  enrollment channel described in
  [§"The enrollment channel"](#the-enrollment-channel-server--executor)
  — push frames travel as an executor → server QUIC stream that
  terminates at the same server-side ingest handler as a direct
  HTTPS POST. `/sessions/{id}` rows acquire AHR events only because
  the executor pushes them; the server does not reach into the
  executor to pull frames.

- `POST /api/v1/sessions/{id}/recording/append`

  Append a batch of length-prefixed AHR record frames to the session's `events.ahr` file.

  Request: `Content-Type: application/vnd.ah.ahr-frames` with the request body being the **raw binary frame buffer**. No JSON envelope, no base64 encoding — the body is bytes-on-the-wire matching exactly what is written to disk in `events.ahr`: a concatenation of length-prefixed records where each frame is `u32 little-endian length || record bytes`. The server validates the length prefixes and rejects malformed buffers.

  Required request headers:
  - `X-AH-Last-Event-Seq`: the highest event sequence number contained in this batch (decimal integer). Echoed back in the response so the leader can resume from the right point after disconnects.

  Optional request headers:
  - `X-AH-Frame-Count`: integer count of frames in this batch. Used as a sanity check; the server may reject mismatched batches with `400 Bad Request`.
  - `X-AH-Recording-Segment`: the segment of a live, direct or continuation session's recording the batch belongs to (decimal `u32`, from 1; [Auto-Daemonization.md § AHR streaming upstream](../Auto-Daemonization.md#ahr-streaming-upstream) item 3 has the segment model). Absent means segment 1. An append to segment `n + 1` when segment `n` is finalized opens it; an append to a finalized segment, or to a segment more than one past the last finalized one, is `409 Conflict` with `{"error": "recording segment finalized" | "recording segment out of order", "segment": <sent>, "open_segment": <the one the server takes>}`, and nothing is written. Sequence numbers run on across segments. A session under recording generations has one segment and ignores the header.
  - `X-AH-Recording-Generation`: required for a session whose recording only its origin uploads, under recording generations (`sessions.recording_generation` set, [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow) "Session properties"; today an _imported_ session, `POST /api/v1/sessions/import` below), ignored for any other (live, direct and continuation sessions): the `recording_generation` of the registration the upload belongs to. Without it the append is `400`; naming another generation than the stored one (an upload a re-import superseded) it is `409 Conflict` with `{"error": "stale recording generation", "recording_generation": <stored>, "received_recording_generation": <sent>}`, and nothing is written. The client registers again. [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow), "Recording generation", has the serialization with the re-import's truncation.

  Earlier drafts of this endpoint accepted a JSON body with `frames` (base64-encoded) and `lastEventSeq` fields. That encoding has been retired in favor of the raw binary upload because (a) AHR frames are already a binary format on disk, so base64 inflates the upload by ~33% with no benefit, and (b) the JSON envelope forces both leader and server to allocate the entire batch in memory before parsing. Servers MAY accept the legacy JSON body indefinitely for backward compatibility — when received, it MUST behave identically to a binary upload of the decoded `frames` bytes with `lastEventSeq` moved into the `X-AH-Last-Event-Seq` header.

  Response `200 OK`:

  ```json
  { "acknowledgedSeq": 4287 }
  ```

  The body may be up to 64 MiB (`RECORDING_APPEND_MAX_BODY_BYTES`), above the server's 2 MiB default for other routes: one frame is one record, and the AHR format bounds a frame only by its `u32` length, so a single large record (an imported tool output of several MiB) must fit in an append of its own. A larger body is `413 Payload Too Large`. Clients batch ordinary frames into much smaller appends; the import bounds its frames at 32 MiB ([Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow), "Upload format").

  Response `400 Bad Request` for malformed frames (truncated length prefix, mismatched record bytes, frame-count mismatch). Response `415 Unsupported Media Type` if the body's content type is neither `application/vnd.ah.ahr-frames` nor `application/json`. Response `501 Not Implemented` when the server has no AHR event writer configured for this deployment (e.g., a stateless gateway).

- `POST /api/v1/sessions/{id}/recording/finalize`

  Marks the end of a recording segment, or of the whole recording, and writes an `events.finalized` sidecar for the latter so consumers know the file is complete. Idempotent.

  Request:

  ```json
  { "finalEventSeq": 4287, "end": "segment" }
  ```

  `end` is `"segment"` (a run of the session ended and the session continues under the same id: the segment named by `X-AH-Recording-Segment`, as on `recording/append`, is finalized and the server takes the next one) or `"session"` (the session ended: its last segment and the recording are finalized). Absent means `"session"`. After a `"session"` finalize every append is `409` with `"recording segment finalized"`.

  A resuming run whose predecessor left segment `n` open (a crash) first sends `{"finalEventSeq": <acknowledged_seq>, "end": "segment"}` with `X-AH-Recording-Segment: n`, which finalizes it at the server's acknowledged sequence, then appends to `n + 1`.

  Response `200 OK`:

  ```json
  { "finalizedAt": "2026-04-25T12:30:00Z" }
  ```

  The handler also flushes any registered AHR event writer for the session. Response `501 Not Implemented` if the server has no recordings directory configured. The finalize of a session under recording generations carries `X-AH-Recording-Generation` as its appends do, with the same `400` and `409`.

- `PUT /api/v1/sessions/{id}/direct`

  Register, or update, a live session that runs on the calling machine and reports to that machine's local daemon (a direct launch such as `ah claude`, [Auto-Daemonization.md § AHR streaming upstream](../Auto-Daemonization.md#ahr-streaming-upstream), AD-REQ1). The local daemon calls it over its connection to this server, with the catalog entry's credential, before the session's first `recording/append`, and again whenever the session's status, what it learns of the agent (a model selected after launch, a version detected late), or the session's upgrade state changes. Served by a single-user server; a multi-tenant server answers `404`.

  Required request header `X-AH-Device-Id`: the calling machine's device id (the one `ah` keeps for this machine, as for account-limit batches). It is the session's **origin**: the first registration of `{id}` records it, and every later registration and every `recording/append` and `recording/finalize` of the session must name the same one. The device id is a label the caller declares, not a credential: on a single-user server the credential already carries the user's whole authority, and the origin keeps the sessions of the user's machines apart (one machine's daemon does not overwrite or answer for another's); it does not authenticate the machine.

  The first registration also records the session's **launcher on record**: the user it is authenticated as (none for a credential without a user, such as a single-user server's owner key). A direct session has no task, so this is whose remote-proxy usage records the session takes and serves (`POST /api/v1/llm-proxy/usage`, LRC-REQ1); the registering machine's device token is issued by the same user. A re-registration never changes it.

  Request — only what the server needs to list the session; no working directory, prompt, repository or environment:

  ```json
  {
    "agent": "claude-code",
    "agentVersion": "2.0.15",
    "model": "opus",
    "authMode": "subscription",
    "host": "build-07",
    "description": "nightly flaky-test triage",
    "name": "webui-term-links@agent-upgrades",
    "daemonVersion": "0.6.16",
    "daemonCommit": "3c6591578f8a0e2b9d1c4f7a6e5b3d2c1a0f9e8d",
    "daemonInstance": "primary",
    "status": "running",
    "startedAt": "2026-10-27T10:00:00Z",
    "endedAt": null,
    "runnerBehind": true
  }
  ```

  This is everything the server may learn of the session besides its events: the agent with its version and model, the authentication mode of its credentials, the name of the machine it runs on, the operator's description, the daemon that sends it, the status and the times. `agent` is optional (1–64 ASCII letters, digits, `-`, `_`, `.`). `agentVersion` and `model` are optional, each 1–128 printable ASCII characters, and are sent only when the machine knows them. The model is the launch's (a model chosen after `--`, else `ah`'s `--model`) until the session's `model_selected` event reports the agent's own, which replaces it ([Auto-Daemonization.md](../Auto-Daemonization.md) § AHR streaming upstream, step 0). A launch-time stand-in (`latest`, `default`, `unknown`) is not a value and is omitted, and the server stores an omitted one as not reported (an empty string in `Session.agent`), never as a guess. `host` is optional: the machine's device name (its host name, or `AH_DEVICE_NAME` when set), 1–253 ASCII letters, digits, `-`, `_`, `.`. `description` is optional: the launch's `--description` ([CLI/session.md](../CLI/session.md#ah-session-new)), one line of at most 200 characters with no control characters; a launch without one sends none, and nothing derives one from the working directory. A machine whose host name or description would not pass these rules omits the field instead of having its registration refused. `status` is a session status; `endedAt` is set once the status is terminal. Every registration carries the whole identity, and a re-registration replaces the stored one.

  `name` is optional: the session's name on its machine ([Session-Handles.md](../Session-Handles.md) SH-REQ1), the launch's `--name` or the name its daemon generated, a slug of SH-REQ2 (1–64 characters, `[a-z0-9]` then `[a-z0-9._-]`, at most one inner `@`). A refused name is named by its rule, never echoed; a daemon whose name would be refused omits it. `replace` is optional (default `false`, omitted when false): the launch passed `--replace`. The server claims the name in the host scope the registration names (`host`; this server's own device name when it names none or names one it drops as invalid), and never refuses a registration over a name (SH-REQ5): with `replace` the handle moves to the registered session (the one that held it keeps it, superseded); without it, a name a live session of that host holds is not taken over and the session is given a generated name (`<adjective>-<noun>-<nn>`). A session without a `name` is given a generated one too. Only the first registration claims a handle: a re-registration never changes it. A child session (`<parent>.<suffix>` whose parent is a session of this server) gets no handle of its own; a dotted id whose head names no session is a session of its own and claims one. A registration claimed in this server's own host scope (one with no `host`) never takes a name over: its `replace` is ignored, so another machine's session cannot move the handle of one of this server's own sessions, and a held name gets it a generated one.

  `daemonVersion`, `daemonCommit` and `daemonInstance` name the daemon that sends the registration, so the server shows which build records each session (operator decision of 2026-11-04, [Fleet-Observability.md D6](../Fleet-Observability.md#d6-the-daemons-version-in-a-registration)). All three are optional. A daemon from before that decision sends none of them. `daemonVersion` is what `ah --version` prints for the daemon's binary (a development build's includes its branch), 1–128 ASCII letters, digits, `.`, `+`, `-`, `_`, with any other character sent as `-`. `daemonCommit` is the commit the binary was built from, 7–64 lowercase hexadecimal characters, and is sent only when the build embeds one. `daemonInstance` is `primary` for the daemon that holds the machine's reverse stream, `isolated` for another daemon without a worktree suffix (an `AH_HOME`, an `AH_SOCKET_DIR` or a custom `--acp-uds`), or the `<dirname>-<hash>` suffix of a daemon a dev shell started for an agent-harbor checkout: 1–128 ASCII letters, digits, `-`, `_`, `.`, with any other character of the directory name sent as `_`, and never the checkout's path. A daemon whose values would not pass these rules omits the field. Unlike the agent's version and model, a re-registration that omits one does not keep the stored value: it reports the daemon now sending, which may be a different build.

  `authMode` is optional: the authentication mode of the credentials account the launch picked, `subscription` or `api_key` (operator decision of 2026-11-10, [Auto-Daemonization.md](../Auto-Daemonization.md) AD-REQ6). The server keys a session's cache-warmth surface on it ([Inbox-Prioritization.md](../Inbox-Prioritization.md) § Surface identification). A launch that picked no account omits it, and the server never infers a mode, so the session's warmth stays `unknown`. The registration carries no plan or plan state, and names no account: any account may serve the session, as the repository and resource access rules allow (operator decision of 2026-11-10). The server reads the plan and plan state from its account-limits ledger, for the account that served the session's latest recorded request; until a request is recorded the estimate uses the registered mode alone. Any other value is refused with `400`, naming the field. Like the agent's model, a re-registration that omits it keeps the stored value.

  `runnerBehind` and `agentUpgradePending` are the session's upgrade state as its daemon judges it ([Live-Upgrades.md § Display](../Live-Upgrades.md#display)): its runner is on an older Agent Harbor build than the one installed on its machine, and a new launch of its agent would run another executable. Both are optional booleans, sent only when true, and a daemon sends them only for a `running` session. A re-registration replaces them like the rest of the registration, so one that omits them clears them. The server shows them as the `Session`'s `runner_behind` and `agent_upgrade_pending` while the session is `running`, as reported rather than judged: it sees neither the origin's installed version nor its runners. A daemon from before them sends neither, and its sessions read unmarked.

  `manager` is optional: the session's Manager timing settings, the block a task carries on `POST /api/v1/tasks` and an interactive session on `POST /api/v1/sessions` (`{"autoAnswerTiming": "earliest"}`), as its launch recorded it ([CLI/direct-launchers.md](../CLI/direct-launchers.md)). The server stores it with the session. It grants and withholds nothing: what a Manager may decide for the session is the mandate this server reads for the session's workspace ([Manager-Agent.md](../Manager-Agent.md#the-mandate-and-the-consent-rule) FM-REQ8; _Approved 2026-12-27 by ZK (Manager mandate)._). An `autoAnswer` in the block, sent by a daemon from before the decision, is accepted and its Manager categories are ignored (approval: pending). A re-registration replaces the block like the rest of the registration.

  The server's `SessionView` of a direct session (`GET /api/v1/sessions/{id}`) carries an `origin` object with the same three fields, each absent when the daemon did not report it, and `{}` when it reported none. A session that is not a direct one has no `origin`, and neither has a direct session the server recorded before it kept the daemon, until its daemon registers it again.

  The server's `Session` of a direct session names its origin's host in `workspace.host` and carries the operator's `description` as the label that identifies it in place of the withheld working directory. What is withheld is listed in the session's `withheld` array (`workspace`, `prompt`, `vcs`) and is never filled in with a placeholder: `workspace.mountPath` and `task.prompt` are empty strings, `vcs` is all `null`, and `workspace.snapshotProvider` is empty until the session's own `session_metadata` event names the kind of workspace. Clients show a withheld field as withheld (`ah session show` prints `Workspace: not disclosed by its host (runs on <host>)`).

  Response `201 Created` for a new registration, `200 OK` for an update, both `{ "sessionId": "…", "origin": "…", "handle": { "scope", "qualifier", "name", "display" } }`: `handle` is the one the server gave the session (SH-REQ5), and is absent from a server that claims no handles. The daemon adopts its `name` as the session's name on its machine (SH-REQ3) when all of these hold: the registration sent a `name`; the answered `name` differs from it; the answered `qualifier` folds (lowercase, the device-name rule of SH-REQ1) to the same qualifier as the registration's `host`, so a handle given in another scope, such as this server's own for a registration with no `host`, is never adopted; and the session has not changed its name before, that is, its handle history on the daemon's machine has no binding released as `renamed`. The last rule makes the adoption happen at most once per session: a daemon registering one session with several servers that answer different names follows the first and keeps that name. When the answered name is held by another live session on the daemon's machine, or the rename fails, the daemon logs a warning and keeps its name; the registration and the upload go on. The next registration carries the adopted name, which the server keeps (it gives a session its handle once). Response `409 Conflict` (`{"code": "session_conflict"}`) when `{id}` is a session this server holds that was not registered by this origin — a session it placed itself, an imported one, or one another machine registered — and nothing changes. A registration the server fails to write for any other reason is `500`, never `409`. `400` for a missing device id or a malformed body. Response `410 Gone` (`{"code": "session_deleted"}`) when `{id}` is a session deleted on this server (`DELETE /api/v1/sessions/{id}`): nothing is created, and the same `410` answers the session's `recording/append` and `recording/finalize`. The daemon reads it as "stop": it never registers or uploads that session to this server again, and deletes its own copy of the session (operator decision, 2026-11-12, [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12), decision 6; before it the daemon kept its copy). A daemon whose upload of the session already ended learns of the deletion from the `sessionDeleted` request of its reverse stream instead (`GET /api/v1/daemon-channel` below). A `404` is different: the server lost the session, and the daemon registers it again.

  The session's status is its origin's: the server records what a registration names and writes no event of its own into the session's recording (a server-written record would take the sequence number of the origin's next one), not on a status change and not when it restarts with the session still running.

  For a registered direct session, `recording/append` and `recording/finalize` (above) without `X-AH-Device-Id`, or naming another origin, are `403 Forbidden` and write nothing. An append for an id the server does not hold stays `404`; the daemon then registers the session again.

- `GET /api/v1/daemon-channel`

  The reverse stream of a local daemon (Auto-Daemonization.md § Daemon as local proxy, item 6). The daemon holds it open on its connection to this server, with the catalog entry's credential and `X-AH-Device-Id`, so the server can reach the direct sessions of that machine without any inbound connection to it. `text/event-stream`. The first event is named `hello`, with data `{"hubId", "generation"}`: `hubId` names this server process (random, the same on every stream it serves while it runs) and `generation` is the stream's generation for the machine. The server keeps one stream per machine and ends the older when a newer opens, so a daemon whose catalog reaches this server by two addresses holds the stream through one entry, recognised by `hubId`, and opens none through the other ([Fleet-Observability.md](../Fleet-Observability.md) § 3.2). A daemon that does not read `hello` ignores it as an event it does not know. After it, each event is named `request` and its data is one JSON object with an `id` the server chose and a `kind`:
  - `attach`: `{"id", "kind": "attach", "sessionId", "attach": <AttachSessionTerminal>}` — the same request the enrollment channel carries ([Executor-Enrollment.md §6.3](../Executor-Enrollment.md), `AttachSessionTerminal`): mode, backlog and viewport. The daemon answers on `POST /api/v1/daemon-channel/{id}` below.
  - `attachInput`: `{"id", "kind": "attachInput", "data": <base64>}` — follower-protocol bytes from the attached client (length-prefixed `InjectInput` / `PtyResize` frames), for the attachment `id`.
  - `attachClose`: `{"id", "kind": "attachClose"}` — the attached client went away.
  - `diff`: `{"id", "kind": "diff", "sessionId"}` — the session's diff, as `GET /api/v1/sessions/{id}/diff` would answer it on that machine.
  - `logs`: `{"id", "kind": "logs", "sessionId", "query": {"tail"?, "level"?, "since"?}}` — the session's logs, as `GET /api/v1/sessions/{id}/logs` with that query would answer them on that machine (its terminal output among them). The server asks for them on each logs request; they are not uploaded.
  - `participants`: `{"id", "kind": "participants", "sessionId"}` — the session's roster and live attachments, as `GET /api/v1/sessions/{id}/participants` would answer them on that machine, which serves every attachment, the ones this server relays included.
  - `fsSnapshots`: `{"id", "kind": "fsSnapshots", "sessionId", "query": {"branchable"?, "limit"?}}` — the session's filesystem snapshots, as `GET /api/v1/sessions/{id}/fs-snapshots` with that query would answer them on that machine (`snapshotsDisabled` included).
  - `files`: `{"id", "kind": "files", "sessionId", "query": {"status"?, "path"?, "snapshotId"?, "page"?, "perPage"?}}` — the session's changed files, as `GET /api/v1/sessions/{id}/files` with that query would answer them on that machine (measured, for an in-place session, from the Git launch baseline only that machine records). The query is the client's, unchanged: filters and pagination are applied by the origin.
  - `fileMetadata`: `{"id", "kind": "fileMetadata", "sessionId", "path", "query": {"snapshotId"?}}` — one file's metadata, as `GET /api/v1/sessions/{id}/files/{path}` would answer it there.
  - `fileContent`: `{"id", "kind": "fileContent", "sessionId", "path", "query": {"snapshotId"?}}` — one file's raw content, as `GET /api/v1/sessions/{id}/files/content/{path}` (with no `Range`) would serve it there.
  - `fileDiff`: `{"id", "kind": "fileDiff", "sessionId", "path", "query": {"snapshotId"?, "context"?}}` — one file's diff, as `GET /api/v1/sessions/{id}/diff/{path}` would answer it there.
  - `prompt`: `{"id", "kind": "prompt", "sessionId", "request": <SessionPromptRequest>, "sentAtMs"?}` — a message for the session, answered as `POST /api/v1/sessions/{id}/prompt` with that body would answer it on that machine, for a local caller that presents no credential (§ Send Prompt to Existing Session, "A direct session" below). `request.operationId` is always set: the caller's, or one this server generates. The origin delivers only to a session it uploads to this server (it holds an upload record for it under the catalog entry that holds the stream), as for `sessionDeleted`: a server may write only to what it was given. A request naming any other session is answered `404` `{"code": "session_not_found"}` and nothing is delivered (review, 2026-11-17).
  - _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ `managerDecision`: `{"id", "kind": "managerDecision", "sessionId", "request": <ManagerDecisionDelivery>}`. It carries a Manager decision for the session, answered as `POST /api/v1/sessions/{id}/manager-decision` with that body would answer it on that machine, for a local caller that presents no credential, as for `prompt` (§ Deliver a Manager decision): the origin trusts this stream and the relayed `claimant`, and makes the claim, wait and consent checks itself. `request.operationId` is always set. The origin delivers only to a session it uploads to this server, as for `prompt`. A request naming any other session is answered `404` `{"code": "session_not_found"}`, and nothing is delivered.
  - ☐ Proposed, M9h (2026-12-01): `viewerIntent`: `{"id", "kind": "viewerIntent", "sessionId", "intent": <ViewerIntent>}`. It carries a decided intent for the session to its live viewers, as the daemon's own viewer registry delivers it ([Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md#intent-delivery-to-session-viewers-proposed)). It answers `{"status": 200, "body": {"outcome": "delivered"}}` when a viewer took it and `{"outcome": "no-viewer"}` when none did. The origin delivers only to a session it uploads to this server, as for `prompt`; a request naming any other session is answered `404` `{"code": "session_not_found"}`.
  - _Approved 2026-12-05 by ZK (sudo and egress approval transport)._ `gateDecision`: `{"id", "kind": "gateDecision", "sessionId", "decision": {"gate", "requestId", "verdict", "scope", "credential"?}}`. It carries a person's decision on a sudo or egress request the session's launcher parked, answered as `POST /api/v1/sessions/{id}/sudo-approvals/{requestId}/decision` (or `…/domain-approvals/…`) would answer it on that machine: `200` `{"id", "resolved": true}` once it is sent down to the session's recorder, `404` when the request is not parked there, `503` when the recorder cannot be reached ([Sandboxing/Sudo-Broker.md § Approval transport](../Sandboxing/Sudo-Broker.md#approval-transport)). `verdict` is 0 allow, 1 deny, 2 allow and persist, 3 deny and persist; `scope`, for a persisting verdict, 0 session, 1 user, 2 project, 3 organization; `credential`, the fallback backend's transient credential, comes with an approval only and is never logged. The origin delivers only to a session it uploads to this server, as for `prompt`, and never relays it further; the server waits 4 s for its answer, as for a claim.
  - _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._ `claimItem`: `{"id", "kind": "claimItem", "sessionId", "itemId", "claimant"}` and `releaseClaim`: `{"id", "kind": "releaseClaim", "sessionId", "itemId", "claimant"}`. They claim and release an item of a direct session at its origin, answered as `POST` and `DELETE /api/v1/inbox/items/{itemId}/claim` would answer them on that machine, for a local caller that presents no credential (§ Claim an inbox item): the claimant is the one this server relays, and the claim is the origin's ordinary lease, with its `expiresAt`. The same session rule as for `prompt` applies.
  - _Approved 2026-12-04 by ZK (FM25 S7: the user's send wins, managerComposing, stop-manager)._ `stopManager`: `{"id", "kind": "stopManager", "sessionId", "itemId"}`. The user stops the Manager on an item of a direct session at its origin, answered as `POST /api/v1/inbox/items/{itemId}/stop-manager` would answer it on that machine for a local caller that presents no credential (§ Stop the Manager's activity on an item), within 4 s as a claim. The same session rule as for `prompt` applies.
  - ☐ `fileAction`: `{"id", "kind": "fileAction", "sessionId", "idempotencyKey", "request": <the body of POST /api/v1/sessions/{id}/file-actions>}` — a UI action on the session's workspace, applied by the origin as that route specifies ([UI-Actions-On-Session-Files.md](../UI-Actions-On-Session-Files.md)), answered `{"status", "body"}` with the route's answer. Only for a session the origin uploads to this server, as for `prompt`.
  - `sessionDeleted`: `{"id", "kind": "sessionDeleted", "sessionId"}` — this server deleted the session (`DELETE /api/v1/sessions/{id}`), and the origin deletes its own copy (operator decision, 2026-11-12, [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12), decision 6). The server sends one for every session of this origin it deleted and the origin has not acknowledged: at the deletion when the origin's stream is live, and again on every new stream of the origin until it is acknowledged. The origin deletes its copy as a local `DELETE` would (no `session.finished` is published again) and acknowledges with `{"status": 204}` once it holds no copy, its copy having been deleted or never held; the server then forgets the request. The origin deletes only a session it uploads to this server (it holds an upload record for it under the catalog entry that holds the stream): a server can delete only what it was given, so a request naming any other session is acknowledged `204` with nothing deleted, as one the origin holds no copy of on this server's behalf (amended 2026-11-14 when building it; otherwise any server in an origin's catalog could delete that machine's sessions, including ones uploaded only elsewhere). Any other answer, or none, is not an acknowledgement, so a daemon that predates this kind (and answers it as unknown, or not at all) keeps being sent it on its later streams. The server keeps the unacknowledged deletions across its own restarts.
  - ☐ Proposed (ANC-REQ3, 2026-12-01): `standingDigest`: `{"id", "kind": "standingDigest", "sessionId", "digest": {"label", "tokenName", "unacknowledged", "notificationId"}}` — the condition of a responsibility's one standing entry in the queue of the session holding it, "`unacknowledged` unacknowledged digests for `label`" ([Agent-Notification-Channel.md](../Agent-Notification-Channel.md) ANC-REQ3). The server sends it whenever a digest addressed to the responsibility is published or acknowledged, and for every bound responsibility on each new stream of the origin, so a line lost while the origin was away is restated. The origin writes the entry for a session it uploads to this server only (the rule of `prompt`; any other is answered `404` `{"code": "session_not_found"}`), composing its text from the checked fields: it appends the entry, replaces it when the count changed, leaves it when it says the same, and retracts it at `0`. It answers `{"status": 200, "body": {"outcome", "eventId"}}`, `422` for a field that fails its check. Nothing is reported to the server as delivered: the digests stay `pending` there.

  Every kind that names a session is answered only for a session this machine sends to this server (one it uploads under a catalog entry naming this server, by any of that server's addresses). For any other session the reads (`diff`, `logs`, `participants`, `fsSnapshots`, `files`, `fileMetadata`, `fileContent`, `fileDiff`) and the writes are answered `404 session_not_found`, except `sessionDeleted`, which is answered `204` with nothing deleted, and `attach` is answered with one `AttachErr` whose code is `session_not_found`: nothing is read, attached, delivered or deleted, and the answer does not say whether the session exists on that machine. A session the machine sends to another server is not this one's to read or drive.

  One stream per origin is live; a newer one replaces the older. The server sends a keep-alive comment at least every 15 s. Served by a single-user server. The daemon opens one such stream per server, and reopens a stream that ends soon after it opened only after a backoff (Auto-Daemonization.md § Daemon as local proxy, item 6).

- `POST /api/v1/daemon-channel/{requestId}`

  The daemon's answer to one `request` of its reverse stream, with the same credential and `X-AH-Device-Id`; `404` for an id the server is not waiting for or that another origin's stream carried.
  - For `diff`, `logs`, `files`, `fileMetadata`, `fileContent`, `fileDiff` and `prompt` (and `managerDecision`, `claimItem` and `releaseClaim`, _Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._; `gateDecision`, _Approved 2026-12-05 by ZK (sudo and egress approval transport)._; ☐ proposed, M9h, `viewerIntent`): `application/json` `{"status": <http status>, "body": <the response, or the error body>}`, at most 16 MiB. A file may be binary and the answer is JSON, so a successful `fileContent` body is `{"path", "snapshotId", "contentType", "bytesB64"}`: the file's bytes in standard, padded base64, with the content type, snapshot and path the origin served them with. A file larger than 11 MiB (whose encoded answer would not fit) is answered `413` with `{"code": "file_too_large_for_relay"}`.
  - For `attach`: `application/vnd.ah.attach-stream`, streamed for as long as the attachment lasts. It starts with one length-prefixed (`u32` little-endian) JSON `AttachOk` or `AttachErr` (the enrollment channel's answers, with their codes), followed, after `AttachOk`, by the session's follower-protocol frames (backlog first, then live output). The server relays it to `WS /api/v1/sessions/{id}/terminal` exactly as it relays an executor's attach stream. Read-only is enforced by the daemon as well: it drops input for a `ro` attachment.

  `GET /sessions/{id}/logs` of a direct session is answered by its origin over this stream, and so are `GET /sessions/{id}/files`, `…/files/{path}`, `…/files/content/{path}` and `…/diff/{path}`: the server relays the origin's status and body, its errors included (an origin's `503 inspection_in_progress` keeps its `Retry-After`, taken from the body's `retryAfterSeconds`), and never answers them from its own inspection store, which holds no launch baseline for a workspace on another machine. It decodes `fileContent` bytes and serves them raw, applying any share-token redaction and answering `Range` requests itself. While no reverse stream of the session's origin is live, the terminal WebSocket and `GET /sessions/{id}/diff` of a direct session answer `503` with `{"code": "origin_unreachable"}` (`origin_no_answer` when the origin does not answer in 5 s for the panel reads, which are the diff, participants, file list, file metadata, per-file diff and snapshot list, and in 30 s for logs and file content; PLB-REQ7 in `WebUI-Task-Page-Load-Budget.md`), and so do `GET /sessions/{id}/logs` (what was uploaded holds no terminal output, so answering from it would print an interactive session as silent) and the file endpoints above; `ah session list` and `show` keep answering from what the daemon uploaded.

  `GET /sessions/{id}/participants` and `GET /sessions/{id}/fs-snapshots` of a direct session are answered by its origin over this stream too (`participants`, `fsSnapshots`; the answer is `{"status", "body"}` as for `diff`), and answer `503 origin_unreachable` while it is not live: the server relays the attachments but does not know the ones made on the machine itself, and knows nothing of its snapshots.

  `POST /sessions/{id}/prompt` of a direct session is delivered by its origin over this stream (`prompt`), as described under § Send Prompt to Existing Session. The answer is `{"status", "body"}` as for `diff`, and the origin has the full 30 s to give it, because a delivery may resume a dormant session.

- `POST /api/v1/sessions/import`

  Register an agent-native session that Agent Harbor never recorded, converted to AHR on the host that holds it, as an _imported_ session; its recording then uploads through the two routes above. The full contract — the key `(origin_node, agent, native_session_id)`, the native-file check and its actions, links between sessions and the credentials — is [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow).

  Request (abridged):

  ```json
  {
    "agent": "claude-code",
    "native_session_id": "0f5c…",
    "device_id": "…",
    "converter_version": 1,
    "native_len": 48213,
    "native_sha256": "9f86d0…",
    "native_prefix": { "len": 40110, "sha256": "2c26b4…" },
    "prefix_stable": true
  }
  ```

  Response `200 OK`:

  ```json
  {
    "session_id": "6c1e…",
    "action": "append",
    "acknowledged_seq": 812,
    "converter_version": 1,
    "native_len": 48213,
    "native_sha256": "9f86d0…",
    "origin_node": "byo-…",
    "recording_generation": 1
  }
  ```

  A sub-agent or fork names its parent by `parent_native_session_id` with `parent_relation` (`sub_agent` or `fork`); the server links it to the imported session of that native id under the same origin node and agent, whichever registers first. When the parent is a session Agent Harbor recorded, which is never imported, the registration also carries `parent_session_id`: the Agent Harbor id of the session that recorded it, from the importing host's recorder ledger. It is allowed only beside `parent_native_session_id` (`400` otherwise). The server sets the session's `parentSessionIds` to `[parent_session_id]` at every registration that names it, when that session exists in the caller's tenant, in place of any link to an imported parent; an id the tenant does not hold leaves the session unlinked by it, is logged, and does not fail the registration. [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow), "Sub-agents and forks".

  `action` is `created`, `verify`, `unchanged`, `append` or `reimport`. `recording_generation` is the value the upload's `X-AH-Recording-Generation` header names; it starts at 1 and rises with every `append` and `reimport`, each of which supersedes the earlier upload. Response `409 Conflict` for an older `converter_version` than the stored one, or when a concurrent registration of the same session won; `400` for a malformed registration; `403` for a credential that may not register (a user's credential on a multi-tenant server, which accepts only the executor's `session_import` token); `501` without a recordings directory.

  Limited per host: 120 requests a minute per `session_import` token's executor (in its organization); for every other credential, which only a single-user server accepts, 120 a minute per device that the `X-AH-Device-Id` header names (the caller's device id, 64 lowercase hex digits, the same value as the body's `device_id`), and 600 a minute for all of the tenant's devices together. A request without the header counts in one "unknown device" bucket, which admits the backstop's 600 a minute (so hosts on an older `ah`, which sends no header, are not held to one device's limit), and also in the 600; a header that is not a device id is `400`. On a multi-tenant server such a credential is `403` before the header is validated or any limit counts it, so a malformed header there is `403`, not `400`. The header is trusted: it protects the server from a looping host, not a hostile one. Past a limit the server answers `429 Too Many Requests` with `Retry-After` (whole seconds until a request is admitted again) before it reads the body or the database. [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow), "Request limits of the import routes", has the decisions, the buckets and the client's pacing.

- `POST /api/v1/sessions/import/held`

  Which of the caller's own import keys the server holds, read-only, for `ah session import --count`. The keys are looked up under the caller's origin node, which is derived as the registration derives it. The full contract is [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow), "Which of a host's sessions the server holds". It reads only the import rows and the recording index, never a recording, and writes nothing.

  Request:

  ```json
  {
    "device_id": "…",
    "sessions": [{ "agent": "claude-code", "native_session_id": "0f5c…" }]
  }
  ```

  Response `200 OK`, one entry per key in request order. The fields after `held` are present only when it is `true`:

  ```json
  {
    "origin_node": "byo-…",
    "sessions": [
      {
        "agent": "claude-code",
        "native_session_id": "0f5c…",
        "held": true,
        "session_id": "6c1e…",
        "converter_version": 1,
        "native_len": 48213,
        "native_sha256": "9f86d0…",
        "recording_generation": 2,
        "acknowledged_seq": 812,
        "finalized": true
      }
    ]
  }
  ```

  Response `400` for more than 500 keys (`SESSION_IMPORT_HELD_MAX_KEYS`), for a malformed key, or without `device_id` when no `session_import` token authenticates. Response `403` for a credential that may not register (as for the registration).

  Limited as the registration is, in buckets of its own: 12 requests a minute per token's executor or per device (`X-AH-Device-Id`), 60 a minute for the unknown device (without the header), and 60 a minute for all of a tenant's devices together; past that, `429 Too Many Requests` with `Retry-After`, before the body or the database is read. The recording `append` and `finalize` routes are not limited this way. [Fleet-Session-Archive.md §3](../Fleet-Session-Archive.md#3-import-flow), "Request limits of the import routes".

- `GET /api/v1/search/sessions?q=<query>&limit=<n>&agent=<agent>&stream=<bool>`

  Search the server's session index (every recorded session, live or imported, indexed in full: messages, tool calls and inputs, bounded tool output, metadata and URLs) for the caller's tenant, and rank what matched; the index, its ranking and its bounds are [Fleet-Session-Archive.md §4](../Fleet-Session-Archive.md#4-index), the hit schema [Federated-Session-Search.md §5](../Federated-Session-Search.md#5-hit-classification--data-schema). A hit carries the session's provenance (`node_hostname`, `native_session_id`, `native_file_path`) where it has one, and `has_filesystem_snapshots` from the session's own snapshot state; since FSA10 it has no `imported` field. `q` is required (`400` without it); `limit` is 1 to 100 (default 20); `agent` keeps one agent's sessions. A hit names only a session the caller may address (its tenant, and its team where teams scope sessions).

  Response `200 OK`:

  ```json
  {
    "query": "jittered backoff after a lease conflict",
    "hits": [
      {
        "session_kind": "agent_harbor",
        "session_id": "6c1e…",
        "task_id": null,
        "title": "Open a pull request for the ledger flush retry.",
        "origin_node": "byo-…",
        "origin_server": null,
        "agent_type": "claude-code",
        "created_at": "2026-10-01T10:00:00Z",
        "updated_at": "2026-10-01T10:00:03Z",
        "matched_snippet": "…The ledger flush now retries with jittered backoff after a lease conflict…",
        "score": 0.96,
        "has_filesystem_snapshots": false,
        "native_session_id": "c3c3…",
        "native_file_path": "/home/u/.claude/projects/-work-ledger/c3c3….jsonl",
        "node_hostname": "build-03",
        "working_directory": "/work/ledger",
        "matched_in": "pull_request_call"
      }
    ],
    "total_hits": 1,
    "truncated": false,
    "index_pending": 0,
    "elapsed_ms": 12
  }
  ```

  With `stream=true` the hits arrive as `hit` events, then the server's `progress` and a `done` event ([Federated-Session-Search.md §3.1](../Federated-Session-Search.md#31-asynchronous-streaming-architecture)): Server-Sent Events when the request accepts `text/event-stream`, newline-delimited `{"event": …, "data": …}` objects otherwise. Before searching, the server catches up the tenant's index as [Fleet-Session-Archive.md](../Fleet-Session-Archive.md) §4 describes, and `index_pending` counts what it has not reached. `503 history-unavailable` when the server has no chat history master key.

  On a single-user server this route and the excerpt below are SDS5 **data endpoints** of the `session-history` source ([Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md) § Daemon authentication as implemented (SDS5)): they accept the GUI token (`AhUiToken`), the WebUI's `ah_ui_session` cookie (`GET`), a validated REST credential, or a session capability token whose grant lists `session-history`; anything else is `401` `data-auth-required`, and a session token without the grant `403` `data-source-not-granted`. Each read is charged to the caller's read budget (a search one snippet per hit, an excerpt one transcript; over budget `403 step-up-required` for a human, `429 read-budget-exhausted` otherwise), credentials in titles, snippets, paths and turns are masked, and the read is audited (SDS6). A multi-tenant server keeps its tenant authentication and scoping and applies the same defenses per caller (Fleet-Session-Archive FSA11; [Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md) § Read budgets on a multi-tenant server): the read budget is per organization and user (the authenticated platform user; callers that name no user, such as an `AhSdkToken`, share one per organization), held in the server process's memory and reset on a restart; over budget is `429 read-budget-exhausted` with `errors.retryAfterSeconds`; hits and excerpts are always masked (hosted has no step-up); and each read is recorded in the organization's audit chain, or not served (`503`).

- `GET /api/v1/sessions/{id}/excerpt?around=<query>&context=<n>&max=<n>`

  The turns of session `{id}`'s index entry around the first `max` (default 3, at most 20) turns that match `around`, with `context` turns (default 2, at most 10) on each side (`ah session show {id} --around`). A session route: the session team scope applies, and another tenant's session is `404`. It is a `session-history` data endpoint, as the search above is, in both deployment modes.

  Response `200 OK`:

  ```json
  {
    "session_id": "6c1e…",
    "query": "jittered backoff",
    "title": "Open a pull request for the ledger flush retry.",
    "agent_type": "claude-code",
    "total_matches": 1,
    "windows": [
      {
        "matched_turn_index": 5,
        "tier": "created",
        "phrase": true,
        "turns": [
          { "turn_index": 4, "kind": "assistant_message", "text": "Running it.", "matched": false },
          {
            "turn_index": 5,
            "kind": "pull_request_call",
            "text": "Bash command: gh pr create …",
            "matched": true
          }
        ]
      }
    ]
  }
  ```

- `POST /api/v1/sessions/{id}/continuations`

  Register the continuation of session `{id}`: a run of an agent that resumed `{id}`'s archived recording on an executor (`ah session resume {id} --agent …`, [Fleet-Session-Archive.md §5](../Fleet-Session-Archive.md#5-resume)). The continuation is a new session whose `continuesFrom` is `{id}`, with the run's terminal status and no placement (no executor claims it); its recording then uploads through `recording/append` and `recording/finalize` above. Registered after the run; the caller's ordinary credentials, in both deployment modes, within the request's tenant.

  Request:

  ```json
  {
    "agent": "claude-code",
    "agent_version": "2.1.300",
    "cwd": "/home/u/project",
    "native_session_id": "4a0c…",
    "origin_host": "nixos-ci-bare-002",
    "started_at": "2026-10-25T10:00:00Z",
    "ended_at": "2026-10-25T10:20:00Z",
    "outcome": "completed"
  }
  ```

  `outcome` is `completed` (the default) or `failed`, and becomes the status. The continuation takes `{id}`'s owner (its team or its personal profile), so a caller who reaches `{id}` reaches the continuation, and uploads its recording, the same way. Response `200 OK`: `{ "session_id": "…", "continues_from": "{id}" }`. Response `404` naming `{id}` when it is not a session the caller may address; `400` for a malformed registration (an agent name outside `[A-Za-z0-9._-]{1,64}`, an empty or over-long id, `ended_at` before `started_at`).

- `POST /api/v1/sessions/{id}/continuations/launch`

  Resume `{id}`'s archived recording on one of the caller's enrolled executors (`ah session resume {id} --agent … --executor <e>`, [Fleet-Session-Archive.md §5](../Fleet-Session-Archive.md#5-resume), "Executor targeting"). The server places a new session, the continuation (`continuesFrom` = `{id}`, `{id}`'s team, status `queued`), on `executor` exactly as it places any session on an enrolled executor, and that executor downloads `{id}`'s recording, installs a native session for `agent`, runs one non-interactive turn of the agent's resume with `prompt` under `ah agent record`, and uploads the continuation's recording. Follow the continuation with `GET /api/v1/sessions/{session_id}` until its status is terminal (`completed` when the agent exited 0, `failed` otherwise); its `task.labels` then carry `agentHarbor.continuation.exitCode`, `.nativeSessionId` and `.uploadedFrames`, or `agentHarbor.continuation.errorCode` and `.errorMessage` (`resume_agent_unavailable`, `resume_source_refused`, `resume_source_unusable`, `resume_unsupported`, `path_refused`, `session_identity_refused`, `executor_unreachable`).

  Request:

  ```json
  {
    "executor": "byo-…",
    "agent": "claude-code",
    "prompt": "Carry on from where we stopped.",
    "cwd": "/home/u/project",
    "continuation_id": "0b8e…"
  }
  ```

  `agent` is `claude-code` or `codex`; `cwd` defaults to the recording's; `continuation_id` is an optional client-chosen UUID: a repeated request with it answers the same continuation instead of placing another. Response `202 Accepted`: `{ "session_id": "…", "continues_from": "{id}", "executor": "byo-…", "status": "queued" }`. Response `404` naming `{id}` when it is not a session the caller may address; `400` for a malformed request, or when `{id}`'s task, or the task of a session `{id}` comes from, has [a limit](../Task-Orchestration-SDK.md#a-task-with-limits-of-its-own) the continuation would run without; `409` naming the executor when it is not one of the caller's connected executors, or does not advertise `sessions.resume` with `archived` in its `sources` (an executor built before the request; [Executor-Enrollment.md §6.8](../Executor-Enrollment.md#68-capability-advertisement)), with the connected ones listed in `connectedExecutors`, or when `continuation_id` names another session; `503` when the server places no sessions on enrolled executors: only a single-user hub with BYO executors does (a hosted deployment answers `503` too, since an executor's recording credential is accepted by a single-user hub only).

- `POST /api/v1/native-sessions/resume`

  Not available in this release. Every server answers `503`, whose `detail` says so and to start a new session instead, before it checks the values of the request or looks up an executor; nothing is recorded or placed. The rest of this entry describes the route for the release that offers it.

  Resume, in place, an agent-native session that Agent Harbor never recorded, on the enrolled executor whose store holds it (`ah session resume --native <agent>:<native-id> --executor <e>`, [Fleet-Session-Archive.md §5](../Fleet-Session-Archive.md#5-resume), "Native session in place"). The server places a continuation (status `queued`) on `executor` exactly as `…/continuations/launch` does. That executor finds the session in the agent's own store, refuses it when a live process owns it, and otherwise runs one non-interactive turn of the agent's own resume with `prompt`, under `ah agent record`, in the working directory the session recorded. It then uploads the continuation's recording. The continuation continues no session of the server: `continuesFrom` is empty, and the label `agentHarbor.continuation.nativeSource` names the source as `<agent>:<native-id>`. It belongs to the caller's selected team (`X-AH-Team`; none: organization-level). Follow it as above. Its outcome labels are those of a launched continuation, and its refusal codes add `resume_source_not_found` (the executor's store does not hold the session; the message names the id) and `resume_source_in_use` (a live process owns it; the message names the evidence).

  Request:

  ```json
  {
    "executor": "byo-…",
    "agent": "claude-code",
    "native_session_id": "4a0c…",
    "prompt": "Carry on from where we stopped.",
    "continuation_id": "0b8e…"
  }
  ```

  `agent` is `claude-code` or `codex`. `native_session_id` is the agent's own session id (a Claude Code session id, a Codex thread id), as a lower-case hyphenated UUID. `continuation_id` is an optional client-chosen UUID: a repeated request with it answers the same continuation. Response `202 Accepted`: `{ "session_id": "…", "executor": "byo-…", "agent": "claude-code", "native_session_id": "4a0c…", "status": "queued" }`. Response `400` for a malformed request (a native id that is not such a UUID among them). Response `409` naming the executor when it is not one of the caller's connected executors, or does not advertise `sessions.resume` with `native` in its `sources` (an executor built before FSA7b), with the connected ones listed, or when `continuation_id` names another session. Response `503` as for `…/continuations/launch`.

#### `POST /api/v1/upgrades/agents` (per-user daemon only)

_Amendment (Live-Upgrades LU-M7). Approved by the operator (Zahary) on 2026-11-26 ("Approve as written"), via the manager agent-upgrades._ This asks the
daemon to upgrade the agents of running sessions now, whatever their
`[upgrades]` policy ([Live-Upgrades.md § CLI](../Live-Upgrades.md#cli)
`ah upgrade <AGENT>…` and `apply` step (3)).

Only the per-user daemon serves it, since only the daemon holds the runners'
control connections. A hub and the hosted control plane answer `404`, and a
daemon that predates the route does the same. The CLI reads a `404` as "this
server cannot upgrade agents" and reports it per session; it is not a failure
of the command.

**Authorization** is that of the daemon's other mutating session routes
(`POST /api/v1/sessions/{id}/stop`, `/pause`): the server's ordinary
authentication, then each named session is resolved with the caller's tenant
context (`require_tenant_session`).

- A session of another tenant or user is not upgraded. With `sessions` the
  request is answered `404` for it, as `stop` answers.
- `agents` and `all` select only the caller's tenant's sessions.

Request:

```json
{ "sessions": ["01J…"], "agents": ["claude"], "all": false, "mode": "asap" }
```

- **Selection.** Exactly one of `sessions`, `agents` or `all: true` names the
  running sessions. `agents` matches the agent the daemon's own session row
  names, never the agent-writable record. Any other combination is answered
  `400`.
- **`mode`** is `asap` (the default) or `now`. `now` is answered `400` by a
  daemon whose build has no `PrepareUpgradeNow` frame. A daemon that has it
  sends `PrepareUpgradeNow` only to runners that are not `runner_behind`. A
  runner that is behind gets the `asap` request, and its entry carries
  `now_unavailable: "runner_behind"`.

Response `200`:

```json
{
  "sessions": [
    {
      "id": "01J…",
      "agent": "claude",
      "outcome": "asked",
      "from": "2.1.312",
      "to": "2.1.320",
      "agent_upgrade_state": "waiting_for_checkpoint"
    }
  ]
}
```

There is one entry per selected running session. `agent_upgrade_state` is
the session's state after the request (`waiting_for_checkpoint`, `upgrading`,
or absent), so the CLI prints its line without a second read.

`outcome` is one of:

- `asked`: `PrepareUpgrade` (or `PrepareUpgradeNow`) was delivered to the
  runner. This covers a session already `waiting_for_checkpoint` from an
  earlier request: the runner prepares once per pending change, so asking
  again is safe. It also covers a session showing `failed (<reason>)`:
  `note_requested` clears that mark.
- `current`: the daemon's recheck finds no other executable for a new launch
  of the session's agent.
- `unknown_agent`: the daemon cannot judge the session (no agent record, or an
  agent it does not know), so nothing is asked.
- `not_delivered`: sending failed (`send_prepare_upgrade` returned an error),
  so the request is not recorded as asked (`note_request_undelivered`).
- `already_upgrading`: the runner announced `RunnerReplacing` and its fence is
  not closed (`UpgradeFrames::state` reads `Upgrading`). Nothing is sent.

With `mode: now`, a runner that is `runner_behind` gets the `asap` request.
Its entry reads `asked` with `now_unavailable: "runner_behind"`.

An explicit request is not held back by the eager trigger's once-per-change
rule, so it may ask again about a change whose upgrade was aborted or rolled
back. Afterwards the change is recorded as asked, so the next eager tick
does not repeat it. A request that was not delivered is not recorded as asked
(`note_request_undelivered`).

#### Paginated Event History

Fast endpoint for the Task Details page — loads the most recent events first and supports lazy scroll-up loading.

- `GET /api/v1/sessions/{id}/events/history?limit=50&before=<timestamp_ms>`

Response `200 OK`:

```json
{
  "events": [
    { "type": "tool_use", "tool_name": "Write", "timestamp": 1714300050000, ... },
    { "type": "thought", "thought": "Analyzing...", "timestamp": 1714300045000, ... }
  ],
  "has_more": true,
  "oldest_timestamp": 1714300000000,
  "total_count": 195
}
```

Query parameters:

- `limit`: Maximum events to return (default: 50, max: 200)
- `before`: Only return events with timestamp < this value (cursor for pagination). Omit for the most recent events.

Events are returned in **reverse chronological order** (newest first). To load older events, use the `oldest_timestamp` from the response as the `before` value in the next request.

**Usage pattern for Task Details page:**

1. On page load: `GET /events/history?limit=50` → renders latest 50 events instantly
2. User scrolls up: `GET /events/history?limit=50&before=<oldest_timestamp>` → loads older events
3. For live updates: subscribe to SSE at `GET /events` (existing endpoint)

When the session is historic (server restarted), events are reconstructed from AHR recording files. The response is identical regardless of whether events come from in-memory state or AHR archives.

#### Conversation Export

Export a session's conversation as a human-readable document.

- `GET /api/v1/sessions/{id}/conversation?format=markdown`

Query parameters:

- `format`: Export format. One of:
  - `"markdown"` (default): emitted in the JSON envelope below for backward compatibility.
  - `"html"`: emitted as `text/html; charset=utf-8` directly in the response body (no JSON wrapping). The HTML is self-contained with inline CSS so it can be opened in any browser or downloaded as a `.html` file.
  - `"pdf"`: emitted as `application/pdf` directly in the response body. The server renders the HTML output through a headless browser (or equivalent) — `"pdf"` is effectively `"html"` plus a render pass and inherits the same content. Servers without a PDF renderer return `501 Not Implemented`; the WebUI hides the PDF option in that case via `GET /api/v1/platform/capabilities` (`pdfExport`).
  - `"json"`: emitted in the JSON envelope with the raw event stream as the content.

Response shape for `markdown` and `json`:

```json
{
  "format": "markdown",
  "content": "# Session: Fix the login bug\n\n**Status:** completed\n...",
  "session_id": "01HVZ6K9T1..."
}
```

Response shape for `html` and `pdf`: the body is the raw document with the appropriate `Content-Type`; the session id and chosen format are echoed in `X-Ah-Session-Id` and `X-Ah-Export-Format` headers respectively. Servers SHOULD also set `Content-Disposition: attachment; filename="session-{id}.{ext}"` so browsers offer a sensible download name.

Content (all formats share the same logical structure; presentation differs):

- Session header with prompt, status, and timestamps.
- User input sections (`## User` / `<section data-role="user">`).
- Agent thinking sections (`## Agent (thinking)` / `<section data-role="thinking">`).
- Tool usage sections (`## Tool: {name}` / `<section data-role="tool-use">`) with arguments.
- Tool result sections with status and output.
- File edit sections (`## File Edit: {path}` / `<section data-role="file-edit">`) with line counts and (in HTML/PDF) a syntax-highlighted unified-diff block.
- Plan sections with entry status.
- Error sections.

#### LLM Traffic

A session's LLM traffic: every request and response the agent exchanged with
its provider, assembled from the session's `LlmRequest` and `LlmTraffic`
events. Each exchange is parsed per provider API and placed on a conversation
thread. The data model, the thread and lane rules and the surfaces are in
[LLM-Traffic-Visualizer.md](../LLM-Traffic-Visualizer.md).

- `GET /api/v1/sessions/{id}/llm-traffic`: `{ sessionId, captured,
capReached?, exchanges: [ExchangeSummary], threads: [TrafficThread], links:
{ web?, timeline? } }`. It takes these query parameters:
  - `q`: a case-insensitive search of the summaries and the redacted bodies;
  - `model`, `thread`, `state`, `tool`;
  - `inference` (default `true`, which hides non-inference traffic);
  - `errors`.

  Exchanges are listed in time order.

- `GET /api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}`: one
  exchange's summary, its headers and raw bodies, its request parsed into a
  conversation, and its response parsed into content blocks. An unknown
  exchange is `404`.
- `GET /api/v1/sessions/{id}/llm-traffic/stream`: SSE. It opens with one
  `snapshot` event: the list with no filter. After that it sends:
  - `exchange`, a new or updated summary;
  - `threads`, the full thread list;
  - `cap_reached`;
  - `end`, once the session has ended. Nothing follows it.

  Events carry no id, so a reconnecting client gets a new snapshot. While the
  session runs, the stream also follows its AHR recording, which is where the
  recorder writes captured traffic.

- `GET /api/v1/sessions/{id}/llm-traffic/export?format=har|jsonl`: a
  download, either HAR 1.2 or claude-trace-shaped JSONL. It takes the list's
  filter, and an unknown format is `400`.

The routes take the ordinary session ownership rule. Every body and header
value is redacted again (`ah_credentials::traffic_redaction`) before it is
served. A shared-viewer scope (`?view=shared` or `?st=`) is refused with
`403 {"code": "llm_traffic_owner_only", "detail": …}`.

#### Feedback

Endpoints for the feedback subsystem agents use to request rich human
input. The full conceptual model — types, attachments, content
directory layout, iframe rendering, `postMessage` protocol, security
model, and content/iframe contract — lives in [Agent-Feedback.md](../Agent-Feedback.md).
This section is the REST contract.

A feedback request flows through four stages:

1. **Create** — `POST .../feedback`. Returns an id and the URLs the
   agent and the WebUI will use for the remaining stages.
2. **Populate content** _(optional)_ — `PUT/DELETE/GET .../content/{path}`.
   For requests that include rich media, agent-authored HTML, or an
   interactive `custom_form`.
3. **Serve content to the WebUI** — `GET .../content/` (HTML) and
   `GET .../content/{path}` (assets). Served with strict CSP and read
   by the WebUI inside a sandboxed iframe.
4. **Respond** — `POST .../respond` from the WebUI, carrying the JSON
   the user (or the iframe's `postMessage` handler) produced.

##### Create a feedback request

- `POST /api/v1/tasks/{taskId}/feedback`

  Request body:

  ```json
  {
    "type": "options",
    "question": "Which dashboard layout should we implement?",
    "attachments": [{ "type": "image", "src": "assets/comparison.svg", "caption": "UX metrics" }],
    "options": [
      {
        "id": "sidebar",
        "label": "Option A: Sidebar navigation",
        "attachments": [
          { "type": "image", "src": "assets/sidebar.png", "width": 600, "height": 400 },
          { "type": "url", "src": "previews/sidebar/", "width": 600, "height": 400 }
        ]
      },
      {
        "id": "topnav",
        "label": "Option B: Top navigation",
        "attachments": [
          { "type": "image", "src": "assets/topnav.png", "width": 600, "height": 400 },
          { "type": "url", "src": "previews/topnav/", "width": 600, "height": 400 }
        ]
      }
    ],
    "timeout": "24h",
    "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7"
  }
  ```

  Field semantics:
  - `type` _(required)_: one of `question`, `options`, `confirmation`,
    `information`, `custom_form`. See [Agent-Feedback.md §Feedback types](../Agent-Feedback.md#feedback-types)
    for the per-type response shapes.
  - `question` _(required)_: Markdown text rendered above the controls.
  - ☐ `tags` _(optional)_: free-form tags, normalized and bounded as in
    [Agent-Feedback.md § Tags](../Agent-Feedback.md#tags) (trimmed, no control,
    format or line/paragraph-separator characters, no `#` after whitespace, at
    most 128 bytes each, case-insensitive duplicates dropped, at
    most 32); a tag the rules refuse is `400` naming it. Absent means `[]`. Every
    feedback request the API returns carries its `tags` (AFB-REQ8).
  - `attachments` _(optional)_: array of [`MediaAttachment`](../Agent-Feedback.md#attachment-data-model).
    Allowed for every type. Cumulative limit per request: 50 MiB across
    all attachments and content files combined. A mockup derived from the
    user's own product carries `derived: { disclaimer }` with the exact
    contract text (implied by `sourceCapture`); a marker without that
    disclaimer, or a `disclaimer` outside `derived`, is refused with `422`
    ([Agent-Feedback.md §Derived mockups](../Agent-Feedback.md#derived-mockups)).
  - `options` _(required for `type: "options"` unless `questions` is given,
    ignored otherwise)_: array of [`FeedbackOption`](../Agent-Feedback.md#options)
    entries. Each option can carry its own `attachments`.
  - ☐ `questions` _(optional, `type: "options"` only)_: up to four questions
    asked together, each `{header, question, multiSelect?, options}`, whose
    options may name the choices they need with `requires`
    ([Agent-Feedback.md → Related options](../Agent-Feedback.md#related-options);
    approved 2026-11-27 by ZK (ah-manager-questions q2); not built). A set
    of `requires` that leaves an option impossible to choose is refused with
    `400`, naming the option.
  - `timeout` _(optional, default 24h)_: ISO-8601 duration or shorthand
    (`24h`, `30m`). After expiry the server moves the request to
    `expired` and emits a `feedback_expired` SSE event.
  - `sessionId` _(required, operator 2026-11-27: a request without it is
    refused with `400`)_: the session that created the
    request. Every feedback request names its session, so an async request is an
    inbox item of that session. Used
    by the loop driver to route the response back via the system-message
    channel.
  - `context` _(optional)_: free-form JSON the WebUI uses for grouping
    and display hints (e.g. milestone id, related file paths).
  - `reframes` _(optional)_: on a request a Manager creates to reframe an
    inbox item, `{inboxItemId, sessionId, requestId?}` naming that item. The
    caller sends it; the server checks only that the named item is waiting in
    the caller's organization's inbox, and refuses one that is not with `400`.
    Reads carry it as stored. A Manager's request is raised as the Manager's
    own session (`sessionId`); one that names another session is refused with
    `403`. A Manager token has every feedback route, as any session token has
    ([Manager-Agent.md → A sub-agent's question](../Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-req55)).
    _Approved 2026-12-01 by ZK (whose request a reframed question is)._
    _Approved 2026-12-02 by ZK (FM-REQ55 simplified: Manager sends reframes,
    full feedback routes)._
  - `origin` _(optional)_: the channel to deliver on. Normally omitted:
    the server copies the origin recorded on the task, so the request
    returns on the channel the task arrived on. A task with no recorded
    origin (one created before origins were recorded) and no `origin` on
    the request is refused with `400`, never defaulted to another channel.
    See [Communication-Channels.md §Channel Symmetry](../Communication-Channels.md#channel-symmetry).

  Response `201 Created`:

  ```json
  {
    "id": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
    "taskId": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
    "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "type": "options",
    "status": "pending",
    "question": "Which dashboard layout should we implement?",
    "attachments": [
      /* echoed */
    ],
    "options": [
      /* echoed */
    ],
    "createdAt": "2026-05-12T10:00:00Z",
    "expiresAt": "2026-05-13T10:00:00Z",
    "links": {
      "self": "/api/v1/tasks/01HVZ6.../feedback/fb-01HVZ6...",
      "respond": "/api/v1/tasks/01HVZ6.../feedback/fb-01HVZ6.../respond",
      "content": "/api/v1/tasks/01HVZ6.../feedback/fb-01HVZ6.../content/"
    },
    "origin": { "channel": "launcher" },
    "delivery": {
      "channel": "launcher",
      "mode": "request",
      "needs": [
        "attachments",
        "annotation",
        "interactive_html",
        "variant_comparison",
        "inline_reply"
      ],
      "unmet": [],
      "link": "https://ah.example/tasks/01HVZ6...?feedback=fb-01HVZ6...",
      "state": "delivered",
      "deliveredAt": "2026-05-12T10:00:00.000Z"
    }
  }
  ```

  The `content` link is present when the request type is `custom_form`,
  when any attachment has a relative `src`, or when the agent has
  uploaded files via the content endpoints (below). Otherwise it is omitted.

  `origin` is the channel recorded on the request and `delivery` the
  `FeedbackChannelDelivery` made on it: `mode: "request"` when the channel
  has every capability the request `needs`, `mode: "announcement"` (with
  the missing capabilities in `unmet`) when it does not, in which case the
  channel carries a notice that links to `link` instead of a reduced
  request. `state` is `delivered`, `retracted` (after withdrawal) or
  `failed` (with `error`; the request stays pending and reachable at
  `link`). `platformMessageId` is kept when the channel reports one.
  `outcomeUnknown: true` marks a `failed` delivery that may nevertheless have
  reached the channel (an interrupted send, or a temporary channel failure);
  withdrawing the request posts a withdrawal notice for it.
  `retractionAttempts` counts retraction attempts that failed transiently and
  are being retried. The
  same two fields appear on `GET .../feedback/{feedbackId}` and in the
  list. See [Communication-Channels.md §Channel Symmetry](../Communication-Channels.md#channel-symmetry).

  When the asking session (`sessionId`) runs on another executor, or the
  task has no workspace on this server, uploaded content is kept in a
  server-held store, and a content file the agent wrote in its own
  workspace on the executor is served by reading it through that executor.

##### Manage the content directory

Agents can stage HTML, images, videos, and supporting data files for a
feedback request under
`.ah/feedback/{taskId}/{feedbackId}/`. Filesystem-co-located agents may
write the directory directly; remote agents upload through these
endpoints.

- `PUT /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/{path}`

  Upload (or replace) a single file. The body is the raw file bytes; the
  request `Content-Type` is preserved as the file's MIME type for
  reference, but the server always serves with a MIME type derived from
  the extension via a trusted table (`png`, `svg`, `mp4`, `webm`,
  `html`, `js`, `css`, `json`, `csv` are recognized; others default to
  `application/octet-stream`).

  Path constraints: `{path}` must be relative, must not contain `..`
  segments, must not begin with `/`, and must match
  `^[A-Za-z0-9._\-][A-Za-z0-9._\-/]{0,1023}$`. Parent directories are
  created implicitly. Per-file cap: 50 MiB. Per-request total cap: 500
  MiB.

  Response `200 OK`:

  ```json
  { "path": "assets/sidebar.png", "size": 84231, "etag": "\"a1b2c3\"" }
  ```

- `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}/content`

  List the content directory.

  Response `200 OK`:

  ```json
  {
    "files": [
      { "path": "index.html", "size": 4128, "lastModified": "...", "etag": "\"...\"" },
      { "path": "assets/sidebar.png", "size": 84231, "lastModified": "...", "etag": "\"...\"" }
    ],
    "totalBytes": 88359
  }
  ```

- `DELETE /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/{path}`

  Remove a single file.

  Response `204 No Content`.

##### Serve content to the WebUI

The same path is read-served by the WebUI when it renders the feedback
iframe. **These endpoints serve every response with the CSP and sandbox
headers described in [Agent-Feedback.md §CSP applied to served content](../Agent-Feedback.md#csp-applied-to-served-content).**

- `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/`

  When `Accept` matches `text/html`, returns `index.html` (or
  `404 Not Found` if the directory has no `index.html`). When `Accept`
  matches `application/json`, returns the file listing from the previous
  section (equivalent to omitting the trailing slash and hitting
  `.../content`).

- `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/{path}`

  Streams the file bytes. Supports the `Range:` header for partial reads
  of large videos. Returns `404` if the file does not exist. Path
  validation is identical to the `PUT` rules.

- `GET /api/v1/feedback-client.js`

  Returns the small JavaScript helper described in [Agent-Feedback.md §Helper library](../Agent-Feedback.md#helper-library).
  Cached aggressively (`Cache-Control: public, max-age=31536000, immutable`).
  Versioned via a hash in the build pipeline; older versions remain
  available for a deprecation window.

##### List / get / respond / withdraw

- `GET /api/v1/tasks/{taskId}/feedback`

  Returns the array of feedback requests for the task, with pagination
  and filtering.

  Query parameters: `status` (`pending`, `answered`, `expired`, `withdrawn`),
  `type` (any of the five types), `page`, `perPage` (default 20). ☐ `tag`: only
  the requests carrying that tag (compared ignoring case); `q`: only the requests
  matching the inbox search grammar over their tags and their session id
  ([Inbox-Prioritization.md § Searching the inbox](../Inbox-Prioritization.md#searching-the-inbox)).
  Each item carries its `tags`.

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "id": "fb-01HVZ6...",
        "type": "options",
        "status": "pending",
        "question": "Which dashboard layout should we implement?",
        "createdAt": "2026-05-12T10:00:00Z",
        "links": { "self": "...", "respond": "...", "content": "..." }
      }
    ],
    "total": 1
  }
  ```

- `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}`

  Full request with `attachments`, `options`, and (once answered) the
  `response` object.

- ☐ `PATCH /api/v1/tasks/{taskId}/feedback/{feedbackId}/tags`
- ☐ `PATCH /api/v1/sessions/{sessionId}/feedback/{requestId}/tags`

  Change a request's tags at any time, whatever its status (AFB-REQ8;
  [Agent-Feedback.md § Tags](../Agent-Feedback.md#tags)). Body: any of `add`
  (array), `remove` (array), `set` (array), `clear` (`true`), applied `clear` or
  `set`, then `remove`, then `add`; `set` with `clear`, or a body with no
  operation, is `400`, as is a tag the normalization refuses. The session form
  finds the request among those the session raised (`404` otherwise), so a
  client holding an inbox item's `session.id` and `requestId` needs no task id.

  Response `200 OK`: `{ "id", "taskId", "sessionId"?, "tags" }`, the tags after
  the change. The change wakes `GET /api/v1/inbox/events` (a `changed` frame,
  reason `rank`) and is logged on the session as `feedback_tags_changed`. A
  change that leaves the tags as they are is a true no-op: it answers `200`
  with the stored tags, writes nothing, sends no frame and logs nothing.

  Neither a restricted Manager token (FM23) nor `TaskOrchestrationSDK`'s
  `AhSdkToken` may call either route (`403`): neither route is on the
  Manager-token or `AhSdkToken` `PATCH` allowlist, pending an operator
  decision on token scope ([Agent-Feedback.md § Tags](../Agent-Feedback.md#tags),
  "Who changes them").

  On a daemon, the session form forwards a change for a session of a connected
  server (a fleet item of its merged inbox, which the daemon's fleet index
  lists and the daemon does not hold) to that server's same route, as the
  answer route forwards an answer
  ([Inbox-Prioritization.md § A fleet's inbox through the local daemon](../Inbox-Prioritization.md#a-fleets-inbox-through-the-local-daemon)).
  That server's answer is relayed, its `tags` cleaned as every connected
  server's tags are (below), and its refusal (`400`, `404`) is relayed with
  its status. The task form is not forwarded: a connected server's item with no
  session is `404` there.

  **Tags from other servers.** The tags a daemon shows of a connected server's
  items, and those a hand-off relay's mirror carries (kept in step with the
  remote request while both wait), are cleaned whatever that server allowed:
  every character a tag may not hold (`Cc`, `Cf`, `Zl`, `Zp`) is removed, each
  tag trimmed and cut to 128 bytes, an emptied tag, a tag with `#` right after
  whitespace, or a case-duplicate tag dropped, and at most 32 kept. A local
  `PATCH` on a hand-off mirror is refused (`409`). The CLI also prints any
  such character of a tag as `\u{XXXX}`, never raw.

- `POST /api/v1/tasks/{taskId}/feedback/{feedbackId}/respond`

  Submit the user's response.

  Request body shape **depends on the feedback type**:

  ```json
  // type: "question"
  { "response": { "text": "Use the sidebar layout — it matches our brand." },
    "comment": "Optional free-text addendum" }

  // type: "options"
  { "response": { "selectedOptions": ["sidebar"] } }

  // type: "confirmation"
  { "response": { "confirmed": true } }

  // type: "information"
  { "response": { "acknowledged": true } }

  // type: "custom_form" — agent-defined JSON
  { "response": { "memoryBudgetMb": 4096, "reviewer": "alice@acme.dev" } }
  ```

  The optional top-level `comment` is preserved alongside any response
  shape and surfaced in the audit trail.

  Response `200 OK`:

  ```json
  {
    "id": "fb-01HVZ6...",
    "status": "answered",
    "response": { "selectedOptions": ["sidebar"] },
    "comment": null,
    "respondedBy": "user@acme.dev",
    "respondedAt": "2026-05-12T10:05:00Z"
  }
  ```

  Side effects: the server appends an entry to the task's
  `Feedback Log` in the milestone file (see [Agent-Feedback.md §Persistence and audit](../Agent-Feedback.md#persistence-and-audit))
  and emits a `feedback_responded` SSE event on the task's session
  stream. Once a session-bound answer is delivered, the session that parked
  the request also receives a `feedback.responded` pointer on its agent
  notification queue — who answered, the request id, and `ah feedback show
<fid> --task <id>` — never the answer itself
  ([Agent-Notification-Channel.md § 3](../Agent-Notification-Channel.md#3-messages-addressed-to-this-agent)).
  `GET /api/v1/tasks/{id}/feedback/{fid}` returns `respondedBy`, the
  authenticated user that answered, when an authentication layer identified
  one.

  **A relayed request is answered where the agent waits.** A request this
  server relayed from a task it handed off to another Agent Harbor server
  ([Communication-Channels.md §Hand-off to another Agent Harbor server](../Communication-Channels.md#hand-off-to-another-agent-harbor-server))
  is answered by forwarding the response to the request it mirrors on that
  server, and recorded here only once that server accepted it. A refusal
  there keeps its meaning (`409 Conflict` for an answer the remote request no
  longer accepts, `400` for one it rejects as invalid); a server that cannot
  be reached is `503 Service Unavailable`, and nothing is recorded.

  **Session-bound feedback is finalized by the durable inbox, so `200 OK`
  does not always mean `answered`.** When the feedback request carries a
  `sessionId`, the response is delivered through the durable session
  delivery inbox required by
  [Session-Lifecycle.md](../Session-Lifecycle.md), and the feedback row is
  finalized by that same transaction rather than beforehand. Delivery is
  liveness-agnostic: a running session is pushed (through its registered
  structured-prompt consumer, or else through the PTY that wraps its TUI),
  and a session that is not running is resumed first. How the session
  happens to be running never decides whether the answer is accepted. The
  status therefore reports what actually committed:
  - `answered` — the durable operation reached `delivered`; the feedback
    row and the session history were finalized together. Over the terminal
    route `delivered` means the answer was written to the session's PTY,
    which cannot report whether the agent consumed it.
  - `pending` — the response was accepted and durably reserved, but the
    operation has not finished yet (typically `pending`, awaiting the
    active session materializer, e.g. because the session is dormant and
    is being resumed). This is a success, not an error: the response is
    committed and will be delivered. Clients that must observe final
    state should poll `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}`
    until `status` becomes `answered`.

  Both outcomes additionally carry the durable operation's identity and
  its honest current state:

  ```json
  {
    "id": "fb-01HVZ6...",
    "taskId": "01HVZ6...",
    "status": "pending",
    "delivery_operation_id": "sdo-01HVZ6...",
    "delivery_operation_state": "pending",
    "message": "Feedback response queued for the active session materializer",
    "response": { "memoryBudgetMb": 4096 },
    "comment": null
  }
  ```

  > **Wire-name inconsistency (intentional, and pinned by a test).**
  > `RespondToFeedbackResponse` serializes these two fields in
  > `snake_case`, while the otherwise-identical fields on `Suggestion` are
  > `deliveryOperationId` / `deliveryOperationState`. Both spellings are
  > asserted in `crates/ah-rest-api-contract/tests/public_contract_tests.rs`,
  > so this is the current contract rather than a documentation slip.
  > Unifying them would be a breaking wire change.

  Responding to a request that is already `answered`, `expired`, or
  `withdrawn` returns `409 Conflict`. An exact replay of the decision that
  was already committed is _not_ a conflict: it returns `200 OK` with the
  committed state and delivers nothing a second time.

  A pending request is never refused because of how its session is running.
  The remaining failures are genuine transport failures, reported with the
  problem type rather than as a feedback-state conflict: the session has no
  reachable transport at all (no structured-prompt consumer, no terminal
  connection, and, when it is not running, no successful resume); a
  registered consumer explicitly refused the frame; or the outcome is
  ambiguous and the operation is quarantined as `uncertain` until it is
  reconciled.

- `DELETE /api/v1/tasks/{taskId}/feedback/{feedbackId}`

  Withdraw a pending request. Idempotent on requests already in
  `withdrawn` state. Returns `409 Conflict` if the request has already
  been `answered` or `expired`.

  Response `200 OK`:

  ```json
  { "id": "fb-01HVZ6...", "status": "withdrawn", "withdrawnAt": "2026-05-12T10:02:00Z" }
  ```

  Withdrawal also retracts the request's delivery from the channel that
  carried it: the platform message is deleted where the platform allows
  it, a withdrawal notice is posted in the same conversation where it does
  not, and an Agent Harbor surface's feed reports the delivery as
  `retracted`. The request's `delivery.retraction` records which
  (`deleted`, `notice`, `feed`).

- `PUT /api/v1/tasks/{taskId}/feedback/{feedbackId}/exploration`

  Record the speculative exploration of an `options` request's candidate
  answers, replacing the stored record
  ([Agent-Feedback.md §Speculative exploration](../Agent-Feedback.md#speculative-exploration)).
  The body is a `FeedbackExploration`; the response is the request, which
  carries the stored record as `exploration` from then on (on `GET` and in the
  list too).

  ```json
  {
    "maxConcurrent": 2,
    "answers": [
      { "answer": "solo", "sessionId": "01HVZ7...", "state": "exploring" },
      { "answer": "team", "sessionId": "01HVZ8...", "state": "exploring" },
      { "answer": "family", "state": "queued" }
    ]
  }
  ```

  `state` is `queued`, `exploring`, `kept` or `pruned`; a `kept` answer may
  name the session continuing its research under the narrowed brief
  (`continuationId`). Refusals: `400` for a request that is not `options`, an
  answer that is not one of its options, a malformed record (duplicate ids, an
  `exploring`/`kept` answer without its session, a `queued` one with one, more
  `exploring` than `maxConcurrent`, a `continuationId` off a `kept` answer), a
  record the request's lifecycle contradicts (anything `kept` while pending;
  on an answered request, a `kept` answer the response did not select or a
  `pruned` one it did, or anything still `queued`/`exploring`; on a withdrawn or
  expired one, anything not `pruned`), and a session that is not the task's;
  `409` for a record that drops an answer, revives a pruned one or changes an
  answer's session, and for a concurrent update; `422` for an unknown field.

- `GET /api/v1/feedback-deliveries?channel={channel}&limit={n}`

  The feedback feed of one of Agent Harbor's own surfaces (`launcher`,
  `tray`, `webui`, `cli`): the deliveries live on that channel
  (`delivered` or `failed`, on a pending request) plus retracted ones, so a
  surface that shows an announcement also learns it was withdrawn. Newest
  first; `limit` defaults to 100 and may not exceed 500. `channel` is
  required. An item whose request shows a mockup derived from the user's
  own product carries `derived` (`{ "disclaimer": "..." }`, the same marker
  as on the attachment), and the surface shows that disclaimer with the
  request ([Agent-Feedback.md §Derived mockups](../Agent-Feedback.md#derived-mockups)).

  ```json
  {
    "channel": "tray",
    "items": [
      {
        "feedbackId": "fb-01HVZ6...",
        "taskId": "01HVZ6...",
        "type": "question",
        "question": "Is this the checkout you had in mind?",
        "status": "pending",
        "delivery": {
          "channel": "tray",
          "mode": "announcement",
          "needs": ["attachments", "annotation", "inline_reply"],
          "unmet": ["attachments", "annotation", "inline_reply"],
          "link": "https://ah.example/tasks/01HVZ6...?feedback=fb-01HVZ6...",
          "state": "delivered",
          "deliveredAt": "2026-05-12T10:00:00.000Z"
        }
      }
    ]
  }
  ```

<a id="the-held-prompt"></a>

##### The held prompt

_Approved 2026-12-06 by ZK (AQA-REQ4 and the held prompt)._ Requirement:
[AQA-REQ4](../Agent-Question-Automation.md#aqa-req4); where each agent stands:
[Agent-Prompt-Parity.md](../Agent-Prompt-Parity.md).

Every prompt a terminal agent shows (a question, a permission dialog, a safety prompt, a plan
approval, a login or other dialog) reaches the client as one session event, `agent_question`, in
one shape for every kind and every agent. The fields after `options` are optional, so an
event without them reads as a question or a permission prompt.

```json
{
  "type": "agent_question",
  "request": "01HVZ6…:safety-prompt:4",
  "kind": "confirmation",
  "prompt": "Do you want to proceed?",
  "options": [
    { "id": "opt-1", "label": "Yes", "permission": "allow_once" },
    { "id": "opt-2", "label": "No", "permission": "reject_once" }
  ],
  "timestamp": 1796292000000,
  "promptKind": "safety",
  "title": "Bash command",
  "detail": "S1 catalogue candidate",
  "command": "bash -c 'rm -rf /'",
  "danger": {
    "class": "dangerous_removal",
    "reason": "Dangerous rm operation on critical path: /"
  },
  "autoAnswer": { "at": 1796292118000, "optionId": "opt-2" }
}
```

- `kind` is the controls' shape: `single_choice`, `multi_choice` (the agent's `multiSelect`),
  `free_form`, `confirmation`.
- `promptKind`: `question`, `permission`, `safety`, `plan_approval`, `login` or `dialog`. When it is
  absent, options that carry `permission` make it `permission`, else `question` (a
  recorder's `<session>:safety-prompt:<n>` request is a `safety` prompt).
- `options`: every option the agent offers, in its order and wording. Each has:
  - `id`, stable: the agent's own (Codex, ACP), else `opt-<n>`, its 1-based place in the
    agent's order;
  - `label` verbatim; `description` and `preview` when the agent shows them; `recommended`;
  - `permission` (`allow_once`, `allow_always`, `reject_once`, `reject_always`) on a
    permission dialog's and a safety prompt's options. A safety prompt's options carrying it do
    not make it a permission gate: the Manager's consent to answer a gate stays `permissions`,
    and a safety prompt's stays `safety-prompts`;
  - `freeText: true` on an option that takes typed text (the agent's "Other", "Type something");
  - `key`: the key the agent shows for it (`y`, `tab`, `esc or n`).
- `title`: the agent's heading (a header chip, a dialog title). `detail`: its text between the
  heading and the question. `command`: the exact command or operation a permission or safety
  prompt guards. `danger`: a safety prompt's class (`dangerous_removal`) and the agent's own
  sentence for it. `step`: `{ "index", "count" }`, 1-based, for a questionnaire the agent asks one
  step at a time. `autoAnswer`: when the agent answers by itself (Unix ms) and with which option.

The answer is [Answer a held question](#answer-a-held-question)'s `response`, whatever the kind:
`{ "optionIds": ["opt-1"] }` chooses any option, a safety prompt's approving one included;
`{ "optionIds": ["opt-4"], "text": "…" }` chooses an option that takes typed text;
`{ "text": "…" }` answers a free-text question; `{ "confirm": true | false }` stays an alias for
the allowing or refusing option. The route answers `accepted: true` only once the agent took the
answer, and `accepted: false` with a reason otherwise (AQA-REQ2).

<a id="answer-a-held-question"></a>

##### Answer a held question

Registered (2026-11-24, branch `ux-gaps`;
`crates/ah-rest-server/src/handlers/session_question_answer.rs`). ☐ Partial: `accepted: true`
means the recorder took the `DeliverQuestionAnswer` frame; waiting for the
recorder's `SessionResumed`, and the `answer_not_recognized` / `answer_not_confirmed` /
`recorder_timeout` / `session_unreachable` reasons, are not built (AQA-REQ1). Built reasons:
`question_not_held` (no open `agent_question` with that request, or the feedback route's
`409`), `no_recorder`, and `needs_a_human_choice` (a `confirm` answer to a permission gate that
offers no option the confirmation may choose).
Requirements: [Agent-Question-Automation.md AQA-REQ1 – AQA-REQ3](../Agent-Question-Automation.md#aqa-req1).

- `POST /api/v1/sessions/{sessionId}/feedback/{requestId}/respond`

  Answer the question the session is held on, as the person calling. `{requestId}` is the
  `request` of the session's `agent_question` event: a feedback id for an SDK/ACP question, the
  recorder's `<session>:native-question:<n>` for a native TUI question. Request body:

  ```json
  { "response": { "optionIds": ["opt-2"] } }
  ```

  `response` is exactly one of `{ "text": "…" }`, `{ "optionIds": ["…", …] }` (with `"text"`
  beside it for an option that takes typed text) or `{ "confirm": true | false }`, by the
  question's `kind`. On a permission gate `confirm: true` chooses `allow_once` and nothing else
  (an approval never chooses `allow_always`: Agent-Question-Automation rule 3), and
  `confirm: false` chooses `reject_once`, else `reject_always`; when the gate offers no such
  option nothing is typed, the gate stays held, and the answer is `accepted: false` with reason
  `needs_a_human_choice`. `ah inbox approve`, which answers with `confirm`, behaves the same. Any option id the question offers is accepted, an approving one included
  ([The held prompt](#the-held-prompt)).
  - A feedback id is answered as `POST /api/v1/tasks/{taskId}/feedback/{feedbackId}/respond`
    answers it, on the session's task.
  - Any other id is delivered to the session's recorder as `DeliverQuestionAnswer`; the
    recorder drives it into the agent's question and resumes the session as `Human`, marking it
    attended. The route answers when the recorder reports the resume or a refusal, within 15 s.

  Response `200 OK`, accepted:

  ```json
  {
    "accepted": true,
    "request": "01HVZ6…:native-question:1",
    "deliverer": "human",
    "status": "answered"
  }
  ```

  (`status` `pending` on the feedback path when the answer was durably queued, with the
  task-scoped route's `delivery_operation_id` and `delivery_operation_state`.)

  Response `200 OK`, refused — nothing was delivered:

  ```json
  {
    "accepted": false,
    "reason": "answer_not_recognized",
    "message": "The option you chose is no longer shown in the agent's terminal.",
    "request": "01HVZ6…:native-question:1"
  }
  ```

  `reason` is one of `question_not_held`, `needs_a_human_choice`, `session_closed`, `no_recorder`,
  `answer_not_recognized`, `answer_not_confirmed`, `recorder_timeout`,
  `session_unreachable` (meanings: AQA-REQ2). The task-scoped route's `409` maps to
  `question_not_held`, its `400` for a rejected answer to `answer_not_recognized`, its transport
  failures to `session_unreachable`. A client must treat `accepted: false` as a failure and show
  `message`. An exact replay of an accepted answer is `accepted: true` and delivers nothing again.

  Non-2xx only for requests that never reach a question: `400` for a malformed body, `401`/`403`,
  `404` for an unknown session.

<a id="ui-actions-on-session-files"></a>

_Proposed amendment 2026-11-30 (Note 727; gap (b) of a client's
session-driving gap analysis): the RunningAgent permission route answers the
gate too._ `POST /api/v1/sessions/{sessionId}/permissions/{reqId}` with
`{"allow": true | false}` is the answer to a permission gate the session is
held on. Until now it wrote a log line and answered `accepted: true`, and the
gate stayed held. From now on:

- It answers the gate exactly as this route answers it with
  `{"response": {"confirm": <allow>}}`. `{reqId}` is the gate's `request`.
  `true` chooses the gate's `allow_once` option and nothing else: an
  approval never chooses `allow_always`, which grants more than this gate
  ([Agent-Question-Automation](../Agent-Question-Automation.md), rule 3).
  `false` chooses `reject_once`, or else `reject_always`. When the gate
  offers no option the answer may choose, nothing is typed, the gate stays
  held, and the answer is `accepted: false` with reason
  `needs_a_human_choice`; a person (or a client) then names the option.
- The response is `200` with
  `{"session_id", "req_id", "allow", "accepted", "reason"?, "message"?}`.
  `accepted`, `reason` and `message` are this route's: `accepted: false` with
  `question_not_held`, `needs_a_human_choice` or `no_recorder` when nothing took the answer.
- Manager consent is unchanged: the act is deciding a permission, which
  needs `permissions`.

_Proposed amendment 2026-12-01 (Notes 743, 757; finding (1) of a client's
session-driving findings): an ACP session the server launches holds its
agent's permission gates._ Until now the session's ACP client approved every
`session/request_permission` itself, choosing the first option that allows,
and the gate never reached anyone. From now on:

- **Holding.** The ACP client of a session the server launches has a
  turn-control link (§ Interrupt the Current Turn). While it does, it holds
  each `session/request_permission`. The session records an
  `agent_question` of kind `confirmation`: its `request` is
  `<session>:permission:<jsonrpc id>`, its `prompt` is the tool call's
  title, and its options are the gate's options, each with its permission
  kind. Nothing is sent to the agent until a person answers. Without a
  turn-control link, the client approves the gate itself, as before.
- **Answering.** The answer comes through this route, with `confirm`, an
  option id or an option label, or through
  `POST /api/v1/sessions/{sessionId}/permissions/{reqId}`. It reaches the
  ACP client over its turn-control link (`DeliverQuestionAnswer`), and the
  client answers the agent's request with the option the answer names.
  An answer that names no option leaves the gate held.

_Proposed amendment 2026-12-04 (Note 939, a provisional manager decision under
ACI-REQ4): the held gates reach every ACP launch the server makes._ A
session the server launches is driven by the launcher itself
(`ah agent start`, which forwards to the task manager), not by
`ah tui acp-client`, and that launcher opened no turn-control link, so its
gates were still approved. From now on:

- **Both clients.** Every ACP client a launch runs opens the turn-control
  link: `ah tui acp-client`, and the launcher that drives the agent itself.
  It is opened before the session starts, because the first prompt goes
  out then.
- **Confirmed links.** The link is open only once the task manager echoes
  the registration (`RegisterTurnControl` with the same session id). A task
  manager that predates the link reads the frame and says nothing; a client
  that held gates there would never see them answered. Without the echo
  within 5 seconds the client approves the gates itself, as before, and
  warns that it does (`ah tui acp-client` records the warning in the
  session's events too).
- **Not yet:** an interrupt through the launcher that drives the agent
  itself sends the agent `session/cancel`, but that launcher still reports
  the cancelled turn's end as `cancelled`, not as `paused`
  (§ Interrupt the Current Turn).

_Proposed amendment 2026-12-02 (Note 743; finding (3) of a client's
session-driving findings): one answer payload._ This route answered a
feedback request (a numeric `{requestId}`) with the task route's keys,
`selectedOptions` and `confirmed`, and a parked question with `optionIds`
and `confirm`. A client had to know which kind of request it held. From
now on:

- `response` is one of `{ "text": "…" }`, `{ "optionIds": ["…", …] }` or
  `{ "confirm": true | false }`, whatever the request is.
- The feedback route's spellings, `selectedOptions` and `confirmed`, are
  still accepted on either kind of request, as aliases.

##### UI actions on a session's files

☐ Specified (2026-11-25), not built. Requirements, routing and the holder's
algorithm: [UI-Actions-On-Session-Files.md](../UI-Actions-On-Session-Files.md)
(UIA-REQ1 – UIA-REQ12).

- `POST /api/v1/sessions/{sessionId}/file-actions`

  Apply one UI action (`feature.set`, `areq.approve`, `areq.reject`,
  `areq.reword`) to one file of the session's workspace, through the process
  that holds the session (the server itself, an enrolled executor's daemon
  as `WorkspaceOp::FileAction`, or a direct session's origin as the
  reverse-stream request `fileAction`). `Idempotency-Key` is required.

  ```json
  {
    "path": "specs/Whiteboard/features/export-formats.org",
    "baseVersion": "sha256:9f2c…",
    "action": {
      "kind": "feature.set",
      "featureId": "export-formats",
      "field": "priority",
      "from": "P7",
      "to": "P5"
    }
  }
  ```

  `200` `{ "actionId", "state": "applied", "path", "version", "rebased", "noop", "also", "indexStale", "agent": { "notification", "monitorAttached" } }`.
  Problem+JSON refusals with a `code`, nothing changed: `409 base_mismatch`
  (`current: { version, value }`), `409 target_missing`, `410 workspace_gone`,
  `422 action_invalid` / `idempotency_key_reused`, `503 executor_unreachable`
  (`via`, `retryAfterSeconds`; nothing is queued), `503 file_busy`
  (`Retry-After`), `504 executor_no_answer` (outcome unknown; retry with the
  same key). `403` for an agent credential, `404 session_not_found`.

- `GET /api/v1/sessions/{sessionId}/file-actions/{actionId}` → the action's
  record, its `state` now (`applied`, or `overwritten` with `overwrittenBy`
  when a later write undid it), kept 24 h.

#### Milestone Progress

Endpoints for tracking task progress through milestones parsed from `.milestones.org` files. The response is grouped by milestone file because a workspace can contain more than one plan.

- `GET /api/v1/tasks/{id}/milestones` → Get milestone progress for a task.
  Files below the workspace are opened without following links out of it. A
  name that does not lead to a regular UTF-8 file of at most 8 MiB in the
  workspace is left out, with a line in the server's log. At most 2000
  milestone files are read. On a server that has the workspace itself, the
  answer is `503` when that takes longer than 30 seconds.

  Response `200 OK`:

  ```json
  {
    "taskId": "01HVZ6K9T1N8S6M3V3Q3F0X5A1",
    "files": [
      {
        "path": "milestones/Unified-E2E-Implementation.milestones.org",
        "title": "Unified E2E Implementation",
        "currentMilestone": "M2",
        "status": "active",
        "lastUpdated": "2026-05-12",
        "milestones": [
          {
            "id": "M1",
            "title": "Project setup and scaffolding",
            "status": "completed",
            "deliverables": { "done": 2, "total": 2 },
            "verifications": { "passing": 1, "failing": 0, "pending": 0 }
          },
          {
            "id": "M2",
            "title": "Core implementation",
            "status": "in_progress",
            "deliverables": { "done": 1, "total": 3 },
            "verifications": { "passing": 1, "failing": 0, "pending": 1 }
          },
          {
            "id": "M3",
            "title": "Testing and review",
            "status": "planned",
            "deliverables": { "done": 0, "total": 2 },
            "verifications": { "passing": 0, "failing": 0, "pending": 1 }
          }
        ],
        "summary": {
          "totalMilestones": 3,
          "completedMilestones": 1,
          "progressPercent": 33,
          "currentMilestoneTitle": "Core implementation"
        }
      }
    ],
    "pendingFeedback": [
      {
        "feedbackId": "fb-01HVZ6K9T1N8S6M3V3Q3F0X5C1",
        "feedbackType": "confirmation",
        "question": "Approve implementation strategy",
        "createdAt": "2026-05-12T10:00:00Z",
        "status": "pending"
      }
    ]
  }
  ```

  Notes:
  - Milestone data is parsed from `.milestones.org` files in the task workspace.
  - Each file has its own `summary` with aggregate counts across that file's milestones.
  - `deliverables` and `verifications` are count objects, not per-item arrays.
  - `pendingFeedback` lists feedback requests that are blocking milestone progress.

#### Task Diff

Returns the accumulated git diff for a task's workspace, comparing the working
tree against HEAD. This captures all files written by agents during task execution.

- `GET /api/v1/tasks/{id}/research-threads` - List research threads for a task.

  Returns all sessions associated with the task represented as research threads.
  Each session's prompt is used as the thread query, and session status is mapped
  to either `"active"` (running/queued/paused) or `"completed"` (completed/failed/cancelled/stopped).

  Response `200 OK`:

  ```json
  {
    "threads": [
      {
        "id": "sess-abc-123",
        "query": "Research the authentication flow in the codebase",
        "status": "active"
      },
      {
        "id": "sess-def-456",
        "query": "Investigate error handling patterns",
        "status": "completed"
      }
    ]
  }
  ```

#### Feature Catalog

- `GET /api/v1/tasks/{id}/features` - Get the feature catalog for a task.

  Returns features stored in `.ah/loop-state/feature-catalog.json` within the task's
  workspace. Each feature has an id, name, description, status, priority, complexity,
  and optional dependency list. If no feature catalog file exists, returns an empty list.

  Response `200 OK`:

  ```json
  {
    "features": [
      {
        "id": "feat-auth",
        "name": "Authentication",
        "description": "User authentication with OAuth2",
        "status": "in_progress",
        "priority": "P1",
        "complexity": "high",
        "depends_on": []
      },
      {
        "id": "feat-dashboard",
        "name": "Dashboard",
        "description": "Main dashboard view",
        "status": "proposed",
        "priority": "P2",
        "complexity": "medium",
        "depends_on": ["feat-auth"]
      }
    ],
    "total": 2,
    "by_status": {
      "proposed": 1,
      "approved": 0,
      "in_progress": 1,
      "completed": 0,
      "deferred": 0
    }
  }
  ```

  Notes:
  - Returns an empty `threads` array if the task has no sessions.
  - Currently returns ALL sessions for the task. Role-based filtering will be
    added when the loop driver tags sessions with role metadata.

> **Conceptual note.** Diffs in Agent Harbor are properly **diffs between two snapshots**, not properties of tasks or sessions in their own right.
>
> - A **task** can have multiple concurrent AgentHarborFS branches (multi-agent or multi-iteration tasks fork the workspace). There is no single "task diff" that captures what is happening across all branches.
> - A **session** runs inside a single branch and has a starting snapshot and (for completed sessions) an ending snapshot. The "session diff" is the snapshot diff between those two anchors — a derivation, not a primary concept.
> - A **branch** has a base snapshot (the snapshot it was forked from) and a head snapshot (its current tip). The "branch diff" is again a snapshot diff.
>
> The canonical diff endpoint is therefore `GET /api/v1/snapshots/{a}/diff?against={b}`, implemented by the M7 AgentHarborFS snapshot REST surface. M8 implements the AgentHarborFS branch convenience surface on top of that primitive. M9 implements the session convenience diff for Task Details on the same snapshot-backed model. The current `GET /api/v1/tasks/{id}/diff` endpoint is a legacy convenience that picks an opinionated default (the primary branch's head vs HEAD on disk via `git diff`); it is preserved for backward compatibility but **deprecated** in favor of the snapshot-based model.

- `GET /api/v1/tasks/{id}/diff` — **Deprecated.** Get the accumulated workspace diff for a task.

  > **Status: Deprecated.** This endpoint runs `git diff` against the on-disk workspace, which only makes sense when the task has a single active branch and the workspace is a git repository with at least one commit. For multi-branch tasks (parallel agents, arena mode, time-travel forks) the result is ill-defined. New clients should consume the snapshot-based diff model described above; this endpoint will be removed after callers have migrated to the implemented snapshot, AgentHarborFS branch, and session diff endpoints.

  Response `200 OK`:

  ```json
  {
    "taskId": "abc-123",
    "workspacePath": "/tmp/workspace",
    "diff": "diff --git a/src/greeting.py b/src/greeting.py\nnew file mode 100644\n...",
    "stat": " src/greeting.py | 5 +++++\n 1 file changed, 5 insertions(+)",
    "filesChanged": 4,
    "linesAdded": 20,
    "linesRemoved": 0,
    "untrackedFiles": []
  }
  ```

  Notes:
  - The workspace must be a git repository with at least one commit (HEAD).
  - Untracked files are included via `git add -N` (intent-to-add) so they appear in the diff.
  - `filesChanged`, `linesAdded`, and `linesRemoved` are parsed from `git diff --numstat`.

Implemented M7 snapshot endpoints:

- `GET /api/v1/snapshots` — list AgentHarborFS task-management snapshots, optionally filtered by `workspacePath`, `sessionId`, or `branchId`.
- `POST /api/v1/snapshots` — create a snapshot for an explicit `workspacePath`, or for the workspace associated with `sessionId`.
- `GET /api/v1/snapshots/{id}` — return snapshot metadata by local snapshot id or `ah1s:` content id.
- `DELETE /api/v1/snapshots/{id}` — delete snapshot metadata and persisted snapshot content by local id or `ah1s:` content id.
- `GET /api/v1/snapshots/{a}/diff?against={b}` — diff two AgentHarborFS snapshots by local id or `ah1s:` content id. This is the fundamental primitive every other snapshot-derived diff endpoint reduces to.
- `PUT /api/v1/snapshots/{id}/files/{path}`, `DELETE /api/v1/snapshots/{id}/files/{path}`, and `POST /api/v1/snapshots/{id}/directories/{path}` — registered mutation guards that return `403 Forbidden` because snapshots are immutable/read-only resources.

**Hosted deployments.** A hosted session's snapshots are held by its executor, and the server keeps their registry entries. `GET /api/v1/snapshots` lists the organization's executor-held snapshots (of the sessions the caller may address) with its own, filtered by `sessionId` and `branchId`; `GET /api/v1/snapshots/{id}` answers the registry's record; `GET /api/v1/snapshots/{a}/diff?against={b}` is computed by the executor, and both must be snapshots of the same session (`400` otherwise); `DELETE /api/v1/snapshots/{id}` and `POST /api/v1/sessions/{id}/fs-snapshots/reclaim` delete the snapshot on its executor, then its registry entry. Another organization's snapshot answers as a missing one; an executor that is not connected is `503 {"code": "executor_unavailable"}` and the entry is kept ([Hosted-Tenant-Isolation.md §The server's own filesystem](../Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).

Implemented M8 AgentHarborFS branch endpoints:

- `GET /api/v1/branches` — list AgentHarborFS task-management branches, optionally filtered by `workspacePath` or `sessionId`.
- `POST /api/v1/branches` — create a branch from `fromSnapshot` (local snapshot id or `ah1s:` content id), with optional `name` and `sessionId`.
- `GET /api/v1/branches/{id}` — return branch metadata, including workspace path, optional session id, base snapshot, head snapshot, creation time, and update time.
- `DELETE /api/v1/branches/{id}` — delete branch metadata.
- `GET /api/v1/branches/{id}/diff` — convenience that computes the diff between the branch's base snapshot and its head. Equivalent to `/snapshots/{base}/diff?against={head}`.
- `GET /api/v1/branches/{id}/files/{path}` — read file content from the selected branch head snapshot, with path traversal protection and byte `Range` support.

Implemented Editor-Support BranchFS mutation endpoints:

- `PUT /api/v1/branches/{id}/files/{path}` — create or replace a file in the branch head. Request body is raw bytes; `Content-Type` is preserved as metadata when useful. Clients SHOULD send `If-Match: "<head-snapshot-or-manifest-etag>"` or `X-AH-Expected-Head: <snapshot-id>` so stale writes fail with `412 Precondition Failed`.
- `POST /api/v1/branches/{id}/directories/{path}` — create a directory. Supports idempotent success when the directory already exists and `X-AH-Idempotent: true` is supplied; otherwise existing non-directory paths return `409 Conflict`.
- `DELETE /api/v1/branches/{id}/files/{path}` — delete a file or empty directory from the branch head, with the same expected-head guards as `PUT`.
- `POST /api/v1/branches/{id}/moves` — rename/move a file or directory with body `{ "from": "old/path", "to": "new/path", "overwrite": false }`.

All BranchFS mutations return the updated `AgentHarborFsBranchInfo`, including the new
head snapshot id/content id and an ETag clients can use on the next mutation.
Snapshot, branch-base, and read-only share resources reject mutations with
`403 Forbidden`. Stale expected-head values return `412 Precondition Failed`
with Problem+JSON details that include the current head and the client's
expected head. These endpoints are the daemon side of the editor
`FileSystemProvider`, Emacs file-name handler, and Vim/Neovim `BufWriteCmd`
implementations.

Implemented Editor-Support M29 AgentHarborFS sync endpoints:

- `GET /api/v1/agentharborfs/blobs/{algorithm}/{hash}` — read exact CAS blob bytes. The initial implementation supports `algorithm=b3`; unsupported algorithms and invalid hashes return Problem+JSON errors. In a multi-tenant deployment a blob is served only when one of the caller's own snapshots or branches contains it, or one of its own imports holds it (carried in the upload, or fetched and verified from the import's source); otherwise `404`. A hash an import's manifest only names is not the importer's ([Cross-Machine-Branch-Sharing.md](../AgentHarborFS/Cross-Machine-Branch-Sharing.md#lazy-blob-fetch)). In a hosted deployment the blob of a hosted session's snapshot is read from the session's executor, which holds the content: the request names the snapshot (`?snapshot={id}`), and the executor releases the blob only if that snapshot contains it; without `?snapshot` a blob the server does not hold itself is `404`, and the answer names that form. `GET /api/v1/agentharborfs/snapshots/{id}/manifest` likewise serves such a snapshot's manifest from its executor.
- `GET /api/v1/agentharborfs/branches/{id}/manifest` — return the branch head snapshot manifest. Supports `prefix`, `limit`, and `cursor`; `ETag` is the full canonical manifest hash.
- `GET /api/v1/agentharborfs/snapshots/{id}/manifest` — return a snapshot manifest by local snapshot id or `ah1s:` content id, with the same pagination semantics.
- `GET /api/v1/agentharborfs/branches/{id}/ahr` — export the branch head as `application/vnd.ah.ahr`, defaulting to `includeSnapshot=full` so the returned recording carries the manifest, blobs, and snapshot index needed for offline import.
- `GET /api/v1/agentharborfs/snapshots/{id}/ahr` — export a snapshot as `application/vnd.ah.ahr`, with the same `includeSnapshot` query behavior and AHR snapshot payload records as branch export.
- `GET /api/v1/agentharborfs/branches/{id}/status` — return local materialization and fetch-progress shape for the branch head. Local branches report complete materialization/fetch; imported branches report local CAS materialization plus structured import evidence including source blob request counts, verified blob hashes, and hash-mismatch errors.
- `POST /api/v1/agentharborfs/imports` — import a loopback-hosted branch URL into a stable local read-only AgentHarborFS mount. The implementation accepts `agent-harbor://fs/branch/{bid}?host={loopback-http-base}` and, in multi-tenant deployments, requires any share capability token to be supplied out of band so the receiver can fetch source manifests and blobs with `Authorization: Bearer <token>`. Query-string bearer tokens are legacy single-user compatibility only.
- `POST /api/v1/agentharborfs/imports/ahr` — import an uploaded AHR file that carries AgentHarborFS snapshot payload records. The server decodes `SNAPSHOT_MANIFEST`, seeds carried `SNAPSHOT_BLOB` payloads into the receiver CAS, registers a read-only import mount, and reports fetch-needed/offline evidence when a slim manifest entry's blob was not carried. In a multi-tenant deployment only the carried blobs are the import's: an entry whose blob was not carried stays fetch-needed even when the shared store holds those bytes. A manifest entry under a file or symlink entry, or a path named twice, is refused with `400`.
- `DELETE /api/v1/agentharborfs/imports/{id}` — remove the local imported mount and release CAS pins for that import.
- `POST /api/v1/agentharborfs/branches/{id}/prefetch` — for imported branches, fetch and verify a likely-needed set of blobs. The default set includes non-default-ignored files plus the top 200 most-recent manifest entries; `prefixes`, `globs`, and `limit` may narrow the request.
- `POST /api/v1/agentharborfs/share` — issue a loopback share URL and short-lived bearer token for a branch or snapshot export. Multi-tenant responses must not embed the raw bearer token in the URL.
- `DELETE /api/v1/agentharborfs/share/{id}` — revoke a previously issued AgentHarborFS share token.

Implemented M9 session convenience endpoint:

- `GET /api/v1/sessions/{id}/diff` — convenience that computes the diff between the session's starting snapshot and its ending snapshot (or the current head for sessions still running). Equivalent to `/snapshots/{start}/diff?against={end}` with the session's snapshot ids substituted. For sessions whose live workspace is on a remote executor (any enrolled executor — local Tart/Lima VMs included), the server forwards this request as a pull RPC over the executor's QUIC enrollment channel — see [§"Where session data lives"](#where-session-data-lives--and-how-the-server-reaches-it) for the routing contract and [§"The enrollment channel"](#the-enrollment-channel-server--executor) for the transport. Same treatment applies to `/sessions/{id}/diff/{path}`, `/agentharborfs/branches/{id}/diff`, `/agentharborfs/branches/{id}/status`, `/agentharborfs/branches/{id}/files/...`, and any other read endpoint backed by an executor-resident workspace.

Implemented M10 session branching endpoint:

- `POST /api/v1/sessions/{id}/branch` — forks a new session from a persisted AgentHarborFS snapshot owned by the parent session. The request must include `snapshotId`, `momentId`, or both. A `momentId` is the minimal M10 fork reference and resolves against the parent session's snapshots by local snapshot id, content id, or snapshot `name`. M12 adds the richer `POST /api/v1/sessions/{id}/session-branch` endpoint for branching by timeline timestamp, moment, or filesystem snapshot.

  ☐ Planned: a `targetProfile` with `sandbox.kind: "devcontainer"` and
  `executor.selector: "new"` forks into a new devcontainer
  ([Devcontainer-Forking.md](../Devcontainer-Forking.md)).

  **Hosted deployments.** A hosted branch runs on its parent's executor, which holds the parent's snapshot. The snapshot is resolved against the parent's timeline (the server's registry of the snapshots that executor holds); the executor then forks it into a new workspace beside the parent's (`<parent of the workspace>/.ah-session-branches/<child>`) with an AgentHarborFS branch of its own, and the child is placed on that executor, and only there, atomically with its row. `workspaceMount` and `branchId` are the executor's. The server never materializes a snapshot or runs a branch itself. Another organization's session is `404`; a parent whose executor is not connected is `503 {"code": "executor_unavailable"}`, before any session exists. The child carries its parent's conversation by prompt replay: the parent's executor answers the user turns its own recording of the parent holds, the child is launched with them and then the injected message, and the response carries `"contextReconstruction": "replay"` with a warning (an executor's launch cannot resume a native session); a parent its executor recorded nothing for leaves both absent. A branch that fails after the fork (its placement, or a dropped request) has its fork discarded on the executor ([Hosted-Tenant-Isolation.md §Branches](../Hosted-Tenant-Isolation.md#branches)).

  Request:

  ```json
  {
    "momentId": "moment-file_edit-2026-05-13T10:00:02.000Z-hf8ulw",
    "snapshotId": "snap-midpoint",
    "name": "try-auth-alternative",
    "injectedMessage": "Try a different approach to the auth fix"
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "name": "try-auth-alternative",
    "parentSessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "parentSessionIds": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
    "momentId": "moment-file_edit-2026-05-13T10:00:02.000Z-hf8ulw",
    "snapshotId": "snap-midpoint",
    "branchId": "branch-child-1",
    "baseSnapshot": { "kind": "snapshot", "id": "snap-midpoint", "contentId": "ah1s:midpoint" },
    "headSnapshot": { "kind": "snapshot", "id": "snap-midpoint", "contentId": "ah1s:midpoint" },
    "workspaceMount": "/tmp/.ah-session-branches/01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "status": "queued",
    "injectedMessageId": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B9"
  }
  ```

  The child workspace is materialized from the requested snapshot, not from the parent's current head. Parent/child DAG metadata is exposed through `parentSessionIds`, `forkedFrom`, `agentharborfsBranchId`, `baseSnapshot`, and `headSnapshot` on session and task-session responses.

  When the child's agent cannot resume the parent's session (`agy`; see [Agent-Time-Travel.md](../Agent-Time-Travel.md)), the child is launched fresh with the parent's user turns, then the injected message, replayed as its prompt. The response then also carries `"contextReconstruction": "replay"` and `contextReconstructionWarning`, and the child session reports the same two fields, as does a dormant session resumed by replay. Both are absent otherwise.

Snapshot diff returns:

```json
{
  "from": { "kind": "snapshot", "id": "snap-aaa" },
  "to": { "kind": "snapshot", "id": "snap-bbb" },
  "diff": "diff --git a/src/auth.ts b/src/auth.ts\n@@ ...",
  "stat": " src/auth.ts | 12 +++++++-----\n 1 file changed, 7 insertions(+), 5 deletions(-)",
  "filesChanged": 1,
  "linesAdded": 7,
  "linesRemoved": 5,
  "files": [
    {
      "path": "src/auth.ts",
      "status": "modified",
      "linesAdded": 7,
      "linesRemoved": 5,
      "binary": false
    }
  ]
}
```

Where `from` and `to` describe the snapshots being compared and include both local `id` and content-addressed `contentId` values. Snapshot, branch, and session diff responses include stable per-file stats in `files`; binary files report `binary: true` and zero line counts. Branch and session diff responses additionally include a `subject` reference so clients can correlate the derived diff.

#### Task Context Files

Task-associated context files are files in (or near) a task's workspace that the user is encouraged to inspect or edit while the task is running — for example a curated backlog, a dispatcher prompt template, a learned-context cache, an audit checklist, or a user-instruction inbox. The full design rationale lives in [Long-Horizon Task Execution §Context Files API](../Long-Horizon-Task-Execution.md#context-files-api); this section is the REST contract.

The append endpoint backs the WebUI's [Manager-message popup](../WebUI-PRD.md#active-agents-row--manager-popup): the popup writes user follow-up to the task's `instructions` context file, which the Manager Agent reads on its next iteration.

The API is **deliberately generic and abstract**. The daemon lists files by short stable names without hardcoding what each name means. Interpretation of edits is the manager agent's job; the daemon never parses file contents.

**Where a context file may be.** On every deployment a registered path (`taskContextFiles`) is absolute and below the task's `<workspace>/.ah/`, with no `.` or `..` component, and `.ah/` itself is not a symbolic link. Task creation refuses any other path with `400`, and the routes below check it again, with symbolic links resolved, before they read, write or stat it, so a registered entry whose target has left `.ah/` is not served. Content is then read and written from the workspace's directory without following a link, and only in a regular file; a file over 64 MiB answers `413` when it is read. Possession of a task id never reaches a file outside its workspace's `.ah/`.

**Hosted deployments.** A hosted task's context files are in its workspace on its executor, and every route below reads, writes and stats them there, with the same listing, ETags and preconditions. The server checks a registered path lexically at task creation and never resolves it; the executor applies the check above, symbolic links resolved, below the workspace. An executor that is not connected answers `503 {"code": "executor_unavailable"}`.

- `GET /api/v1/tasks/{id}/context-files` → list registered + auto-discovered entries with filesystem metadata populated.

  Response `200 OK`:

  ```json
  {
    "files": [
      {
        "name": "backlog",
        "path": "/work/migration-campaign/.ah/backlog.md",
        "purpose": "Curated panel migration backlog",
        "editable": true,
        "appendOnly": false,
        "lastModified": "2026-04-25T10:00:00Z",
        "size": 12453,
        "etag": "\"abc123\"",
        "source": "registered"
      },
      {
        "name": "instructions",
        "path": "/work/migration-campaign/.ah/instructions.md",
        "purpose": "User-instruction inbox the manager agent reads each iteration",
        "editable": true,
        "appendOnly": true,
        "lastModified": "2026-04-25T11:30:00Z",
        "size": 4096,
        "etag": "\"def456\"",
        "source": "registered"
      }
    ]
  }
  ```

  Field semantics:
  - `name`: Kebab-case identifier, unique per task. Must match `^[a-z0-9][a-z0-9-]{0,62}$`.
  - `path`: Absolute filesystem path on the daemon host.
  - `purpose`: One-line human description; used by UIs to label the entry.
  - `editable`: `false` for files the loop driver owns exclusively (`PUT` returns `403`).
  - `appendOnly`: `true` for inboxes / append-only logs. `PUT` returns `403`; use the sibling `POST .../append` endpoint instead.
  - `etag`: Strong ETag derived from `path` + `mtime` + `size`. Used for `If-Match` on `PUT`.
  - `source`: `"registered"` (declared at task creation via `taskContextFiles` on the `CreateTaskRequest`) or `"auto-discovered"` (the daemon scans `<workspace>/.ah/` one level deep and synthesizes entries for any non-hidden regular file whose name normalizes into a valid `name`). Registered entries win on `name` collisions.

  Response `404 Not Found` when the task does not exist.

- `GET /api/v1/tasks/{id}/context-files/{name}` → return UTF-8 text content of a specific context file.

  Response `200 OK` with `Content-Type: text/plain; charset=utf-8`. Headers:
  - `ETag`: strong ETag for use with `If-Match` on subsequent `PUT`.
  - `Last-Modified`: HTTP date.

  Response `400 Bad Request` if `name` does not match `^[a-z0-9][a-z0-9-]{0,62}$`. The handler **never treats `name` as a path segment** — it looks up the absolute path through the registered/auto-discovered list, so a name can never escape the workspace.

  Response `404 Not Found` if the task does not exist or `name` is not in the listing.

- `PUT /api/v1/tasks/{id}/context-files/{name}` → replace the file's contents.

  Request body: raw UTF-8 text (`Content-Type: text/plain`). Optional request headers:
  - `If-Match: "<etag>"`: optimistic concurrency. Returns `412 Precondition Failed` on mismatch.
  - `If-Unmodified-Since: <http-date>`: alternative concurrency check. Returns `412` if the file has been modified since.

  Response `200 OK`:

  ```json
  {
    "name": "backlog",
    "size": 12881,
    "etag": "\"xyz789\""
  }
  ```

  Response headers include the fresh `ETag` and `Last-Modified`. Writes are atomic (temp+rename).

  Response `400 Bad Request` for invalid `name`. Response `403 Forbidden` if `editable: false` or `appendOnly: true` (use `POST .../append` for the latter). Response `404 Not Found` for unknown task or `name`.

- `POST /api/v1/tasks/{id}/context-files/{name}/append` → append to an append-only inbox (or any editable file).

  Request body:

  ```json
  { "text": "Pause the security reviewer; M2 acceptance criteria changed." }
  ```

  The daemon writes the bytes verbatim — callers are responsible for any leading/trailing newlines they want.

  Response `200 OK`:

  ```json
  {
    "name": "instructions",
    "size": 4192,
    "etag": "\"new789\"",
    "appendedBytes": 64
  }
  ```

  Behaviour notes:
  - The handler creates the file (and any missing parent directories) if it does not yet exist; the listing entry just declares the intended path.
  - No optimistic-concurrency check is performed on append — concurrent appends are serialized at the filesystem layer (`OpenOptions::append(true)`).
  - Response `403 Forbidden` when both `editable: false` and `appendOnly: false` (i.e., the file is loop-driver-owned).

  Response `400 Bad Request` for invalid `name`. Response `404 Not Found` for unknown task or `name`.

#### User Preferences

Per-user preferences stored server-side. Per-user storage is the requirement
(approved by the operator on 2026-11-14): in local (single-user) mode,
preferences are persisted to `~/.config/agent-harbor/preferences.json`; in
multi-tenant mode each user of an organization holds a preferences document of
their own, keyed by the organization and the authenticated user (the JWT `sub`,
or the user id of a hosted browser session). One user's `PUT` is never seen by
another user of the organization, and organizations stay isolated. A caller
with no user identity is the deployment owner and holds a document of its own;
no credential accepted on this route lacks an identity today, because the
ApiKey scheme is not accepted in multi-tenant mode (so no API key has a
document) and an SDK token is refused. The user id is encoded into a single
file name that cannot leave the preferences root and cannot collide with
another user's (lowercase hex of its UTF-8 bytes, or the SHA-256 of an id
longer than 100 bytes); an empty user id is refused. A user with no
preferences document of their own starts from empty preferences (approved by
the operator on 2026-11-17). The organization-level files of the earlier
layout (`<root>/<org>/preferences.json`) are neither migrated nor read: the
store leaves them untouched.
PUT requests use merge semantics: only the fields present in the request body
are updated.

- `GET /api/v1/user/preferences` - Get current user preferences.

  Response `200 OK`:

  ```json
  {
    "auto_show_inbox": true,
    "theme": "dark",
    "open_ide_preference": "vscode"
  }
  ```

  Notes:
  - Returns an empty object `{}` when no preferences have been saved yet.
  - Fields that have never been set are omitted from the response.
  - `open_ide_preference`, when set, is one of `vscode`, `cursor`, or `windsurf`
    and is consumed by the client-side `agent-harbor://task/...` Open IDE flow.
  - `theme`, when set, is the user's WebUI theme, the personal setting
    `ui.theme` as an account preference
    ([Themes.md THM-8](../Design-System/Themes.md#thm-8-the-theme-is-an-account-preference)):
    `system` or a theme id of
    [Themes.md THM-1](../Design-System/Themes.md#thm-1-the-themes)
    (`dark`, `light`, `nocturne`, `fjord`, ...). The server stores it as an
    opaque string (`ah_rest_api_contract::UserPreferences.theme`); clients
    validate it, treat an id they do not know (one a newer release added) as
    unset, and never overwrite it except with the user's own new choice.
    Every surface of the account (the WebUI on any hub, the Desktop App's
    main window and its onboarding wizard) reads it when it starts and
    writes `{ "theme": ... }` alone on every choice. A client that gets
    `401`, `403`, `404`, `405` or `501` here treats the theme as local only
    (no error is shown). ☐ Planned: the server refuses (`400`) a `theme`
    that is not 1–64 characters of `[a-z0-9-]`.
  - `motion` (operator, 2026-11-25; [Themes.md THM-8l](../Design-System/Themes.md#thm-8-the-theme-is-an-account-preference)),
    when set, is the user's `ui.motion` setting as an account preference:
    `system` (follow the device's `prefers-reduced-motion`), `on` or `off`.
    It is a field of `ah_rest_api_contract::UserPreferences`
    (`motion: Option<String>`, merged like `theme` in `merge_preferences`)
    and is synced by clients exactly as `theme` is. The account mirror
    below covers it too.
  - `motion_speed` (operator, 2026-11-25: "We can also have a
    knob for animation speed I guess"; [Themes.md THM-8l](../Design-System/Themes.md#thm-8-the-theme-is-an-account-preference)),
    when set, is the user's `ui.motionSpeed` setting as an account
    preference: `slow` (×1.5), `normal` (×1) or `fast` (×0.6), the factor
    every motion duration is multiplied by while motion is on. It is a
    field of `ah_rest_api_contract::UserPreferences`
    (`motion_speed: Option<String>`, merged like `theme`) and is synced by
    clients exactly as `theme` is. The account mirror below covers it too.
  - The server stores `motion` and `motion_speed` as opaque strings, as it
    does `theme`, so a value a newer release adds needs no server change:
    clients validate them and treat a value they do not know as unset. It
    refuses (`400`, changing nothing) a value that is not 1–64 characters of
    `[a-z0-9-]`, the rule `theme` is planned to follow.
  - ☐ **Account mirror of `theme`** (planned; Themes.md THM-8a). On a local
    single-user server the document above belongs to the machine, so a
    theme chosen there would not reach the user's other machines or the
    hosted app. When the local server holds a platform session (`ah login`,
    the onboarding wizard's Connect Account step), it mirrors the `theme`
    field (and `motion` and `motion_speed`; only those fields) with the signed-in account's preferences on the
    platform hub (`GET`/`PUT {platform}/api/v1/user/preferences` with the
    session's credential):
    - `GET` answers with the account's `theme` when the platform answers
      within 2 s, writing it into the local file; otherwise with the local
      file's value. The other fields always come from the local file.
    - `PUT` with `theme` writes the local file first and answers from it,
      then forwards `{ "theme": ... }` to the platform; a forward that fails
      is retried on the next `GET` that reaches the platform (a
      `theme_unsynced` flag in the local file marks it, and while it is set
      the local value is pushed instead of pulled).
    - On sign-in the account's value, when it has one, replaces the local
      one; when the account has none and the local file has one, the local
      one is pushed (Themes.md THM-8e).
    - Without a platform session nothing changes: the local file is the
      only store.
  - `show_real_cost` (boolean; approved by the operator on 2026-11-14;
    `ah_rest_api_contract::UserPreferences.show_real_cost`, merged like the other
    fields), when unset `true`, is the WebUI's **Show real cost** choice: the
    cost and spending-rate chips of the task details page and the compact cost
    chip of a task card or list row show the real figure when it is `true` and
    the API-equivalent one when it is `false`
    ([WPAR-REQ1](../WebUI-PRD.md#wpar-req1)).
  - `manager_default_auto_answer` is not read: a request that names no session is decided
    under the mandate of its task's workspace
    ([Manager-Agent.md → The mandate and the consent rule](../Manager-Agent.md#the-mandate-and-the-consent-rule);
    approval: pending).
  - ☐ `ui_activity` (operator, 2026-11-23) is, on a multi-user server,
    the user's copy of their personal `[ui.activity]` configuration table
    (the saved GUI style, the style rules, each style's overrides and the
    Executive trigger and budget), with the schema of
    [Executive-Turn-Summary.md → ETS-REQ15, ETS-REQ16](../Executive-Turn-Summary.md#ets-req15-the-gui-style-settings-are-personal-configuration).
    A local server reads and writes that table in the user's configuration
    file instead. The server reads it to decide whether a parked turn gets
    an executive summary. A `PUT` whose `ui_activity` fails the schema is
    `400` with the offending keys named. `GET /api/v1/user/reader-hints` ☐
    returns the reader hints of ETS-REQ6 that do not depend on a view
    (`presence`, `quiet_hours`, `busyness` with its figures, `local_time`).

- `PUT /api/v1/user/preferences` - Update user preferences (merge).

  Request body (only include fields to update):

  ```json
  {
    "auto_show_inbox": false,
    "open_ide_preference": "cursor"
  }
  ```

  Response `200 OK` (full merged preferences):

  ```json
  {
    "auto_show_inbox": false,
    "theme": "dark",
    "open_ide_preference": "cursor"
  }
  ```

  Notes:
  - Merge semantics: fields absent from the request body are left unchanged.
  - The preferences directory is created automatically if it does not exist.

#### Direct Sandbox Jobs (no agent)

Launch, track and destroy an arbitrary process in an isolated substrate
(`local-sandbox` | `vm` | `cloud-vm`) with no agent session — the CI-runner
execution surface (AH2 of the Sovereign CI Fleet campaign). Fully specified in
[Direct-Sandbox-Launch.md](Direct-Sandbox-Launch.md):

- `GET /api/v1/sandbox/capabilities` — Ed25519-signed capability manifest; runner
  labels are derived from it.
- `POST /api/v1/sandbox-jobs` — launch (`Idempotency-Key` honoured; `name`
  unique among live jobs).
- `GET /api/v1/sandbox-jobs[?label=k=v&state=&substrate=&includeTombstones=]` — list.
- `GET /api/v1/sandbox-jobs/{job}` — get by id or name.
- `DELETE /api/v1/sandbox-jobs/{job}[?wait=false]` — idempotent destroy.
- `GET /api/v1/sandbox-jobs/{job}/logs?stream=stdout|stderr&offset=N` — output.
- `POST /api/v1/sandbox-jobs/cleanup` — idempotent teardown from a `cleanupToken`.

`ah sandbox --via-daemon` / `--detach` launch through these endpoints.

#### Executor Fleet

Endpoints for querying registered executor hosts and fleet availability.

- `POST /api/v1/executors/self-enroll` → Mint a single-use bootstrap capability
  for **the calling user's own machine**.

  This is the endpoint behind automatic enrollment
  ([Executor-Enrollment.md §2.4](../Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)):
  a per-user daemon that holds a platform session calls it with that session's
  bearer token, then redeems the returned token at the existing
  `POST /api/v1/executors/enroll`. No human copies anything.

  Request:

  ```json
  {
    "device_id": "9f2c4b7e1a3d5c8f0b6e2a4d7c9f1b3e",
    "device_name": "alice-mbp",
    "platform": { "os": "macos", "arch": "aarch64", "version": "15.4" }
  }
  ```

  Response `200 OK` — the same shape the operator-facing
  `POST /api/v1/executors/bootstrap-token` returns:

  ```json
  {
    "executor_id": "byo-9f2c4b7e1a3d5c8f-7ec88a84be028e05f97a70990b8e8863",
    "bootstrap_token": "<single-use, ≤15 min>",
    "expires_at_unix": 1799999999,
    "fleet_url": "https://exec.agent-harbor.com:443"
  }
  ```

  Differences from the operator endpoint, all deliberate:
  - **Permission**: `executor.self_enroll`, granted to ordinary members by
    default — not `executor.admin`/`ManageExecutors`. Adding your own laptop is
    not an administrative act on a shared fleet (§2.4.5). The roles that only
    read (`viewer`, `billing_admin`) do not enroll a machine.
  - **Scope**: the resulting executor is **owner-scoped**. Placement considers
    it only for sessions whose requesting principal is the enrolling user,
    until it is widened (`ah login share --team <id>`).
  - **Identity**: `executor_id` is derived deterministically from
    `(tenant, device_id)`, so a machine that was reaped and comes back is bound
    to the **same** executor row rather than creating a second fleet entry.
    `device_name` is display metadata and is never an identity — note the
    example id above, whose display half is an org-salted blinding of the
    `device_id` rather than the device's name: an executor id is visible to
    every member of the org, so it must not hand out the value the daemon
    presents at the mint.
  - **Idempotency**: repeated calls for the same `(user, device_id)` while a
    valid SVID is outstanding return `409 enrollment_already_active` with the
    existing `executor_id`, so a daemon restart cannot fragment the fleet.

  Errors: `403 self_enroll_forbidden` (tenant policy withholds the permission —
  the body names the policy so the daemon can say so), `429` under the standard
  per-user mint rate limit, `503 enrollment_disabled`.

  `403 self_enroll_forbidden` also covers two adjacent refusals, because both
  are "you may not enroll this device" rather than a distinct condition a
  caller could act on differently: a request that carries no authenticated
  principal (there would be nobody to own the resulting executor), and a
  `device_id` that is already bound to a **different** principal's live
  enrollment in the same tenant. The second deliberately does **not** reuse
  `409 enrollment_already_active`: that response carries the existing
  `executor_id`, and handing it to a principal who does not own the device
  would confirm the device's presence in the fleet to whoever guessed it.
  A `device_id` that is not the §2.4.3 rendering (32 lowercase hex characters)
  is `400 invalid_device_id`; oversized display metadata is
  `400 invalid_device_name` / `400 invalid_platform`.

- `GET /api/v1/executors` → List registered executors.

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "name": "linux-build-01",
        "os": "linux",
        "arch": "x86_64",
        "status": "available",
        "capabilities": ["zfs", "docker", "devcontainer"],
        "currentSessions": 0,
        "maxSessions": 4,
        "lastHeartbeat": "2025-09-30T17:19:55Z"
      },
      {
        "name": "macos-arm64-01",
        "os": "macos",
        "arch": "aarch64",
        "status": "busy",
        "capabilities": ["apfs"],
        "currentSessions": 2,
        "maxSessions": 2,
        "lastHeartbeat": "2025-09-30T17:19:58Z"
      }
    ],
    "total": 2
  }
  ```

  Query parameters:
  - `os`: Filter by OS (`linux`, `macos`, `windows`)
  - `status`: Filter by status (`available`, `busy`, `offline`)

- `GET /api/v1/executors/summary` → Per-OS executor counts for dashboard display.
  Wherever BYO executors are enabled (a hosted deployment, a single-user
  `ah server start` hub) it also counts each live enrolled executor (an active
  gateway lease) not already in the host registry, as available, under the OS
  its `os.*` feature advertises (`unknown` without one) — the executors
  `GET /api/v1/executors` lists (Self-Hosted-Fleet M14).

- `GET /api/v1/fleet/servers` → The local daemon's connected servers
  (Self-Hosted-Fleet M14): `{"servers": [{"name", "url", "state"}]}`, `state`
  one of `connecting`, `online`, `offline`. Empty on a server connected to no
  other.

- `GET /api/v1/fleet/servers/{name}/executors` → The connected server
  `name`'s `GET /api/v1/executors` response, read by the daemon over its
  connection with the catalog entry's credential. `404` for an unknown name,
  `503` while the server is not reachable, otherwise the server's own error.

  A task created with the label `agentHarbor.server: <name>`
  (`POST /api/v1/tasks`) is created on that connected server instead of here:
  the label is removed, the rest of the request (including
  `agentHarbor.executorId` and `requires`) is sent as is, and the server's
  answer is returned with `origins: [{"sessionId", "server", "executorId"}]`.
  A server holding no connections refuses such a task with `400`. A task that
  names no repository, no `workspace_path` and no starting point runs in a
  scratch workspace created for it.

- **Fleet sessions on the local daemon (Self-Hosted-Fleet M15).** On a
  single-user server with connected servers — the workstation's resident
  daemon — the session endpoints the local WebUI reads also answer the
  sessions of those servers, from the daemon's lifecycle index. A session the
  daemon holds itself is always answered locally first.
  - `GET /api/v1/sessions` merges them into the list (sorted and paged with
    the local sessions, counted in `total`, filtered by `status` and `agent`;
    a list scoped by `task_id` or `project_id` has none). A fleet session's
    origin is its task labels `agentHarbor.server` (the catalog name) and
    `agentHarbor.executorId` (the enrolled executor, when it runs on one);
    the index carries no prompt.
  - `GET /api/v1/sessions/{id}` answers the connected server's own view of
    the session, read over the daemon's connection, with the origin labels
    added (the index's view while the server cannot be asked).
  - `GET /api/v1/sessions/{id}/events` streams the session's `status` (a
    `session` event now and on every change the index records) until it
    leaves the index; it does not raise the session.
  - `GET /api/v1/sessions/{id}/pty` relays the server's PTY stream of the
    session, the session raised to its full stream while it is open; it ends
    when the server's does (for an ended session, after its replay).
  - `WS /api/v1/sessions/{id}/terminal` is bridged to the session's terminal
    on its server, which the daemon opens with the catalog entry's credential
    (the transport `ah session attach` uses through the daemon); the session
    is raised to its full event and PTY stream while the socket is open.
    The daemon sends a WebSocket Ping every 20 s and closes a socket that
    has sent nothing (a Pong included) for 45 s, so a half-open connection
    does not keep the session raised.
    `mode=observer` is passed on and enforced by the daemon too. Both
    framings are served (the JSON envelope the WebUI panel reads, and
    `framing=binary`). A failure to open is answered before the upgrade
    (`503` while the server is unreachable, else the server's refusal).

  Response `200 OK`:

  ```json
  {
    "linux": { "total": 3, "available": 2, "busy": 1, "offline": 0 },
    "macos": { "total": 2, "available": 0, "busy": 2, "offline": 0 },
    "windows": { "total": 1, "available": 1, "busy": 0, "offline": 0 }
  }
  ```

- `GET /api/v1/executors/fleet-availability` → Availability grouped by OS for fleet assignment planning.

  Response `200 OK`:

  ```json
  {
    "linux": {
      "available": 2,
      "hosts": [
        { "name": "linux-build-01", "status": "available" },
        { "name": "linux-build-02", "status": "available" }
      ]
    },
    "macos": {
      "available": 0,
      "hosts": [{ "name": "macos-arm64-01", "status": "busy", "currentSession": "01HVZ..." }]
    },
    "windows": {
      "available": 1,
      "hosts": [{ "name": "windows-11-01", "status": "available" }]
    }
  }
  ```

- `POST /api/v1/executors/fleet-availability/check` → Validate whether a fleet configuration can be satisfied.

  Request:

  ```json
  {
    "shape": {
      "linux": { "min": 1, "max": 2 },
      "macos": { "min": 1 }
    },
    "requiredHosts": ["linux-build-01"]
  }
  ```

  Response `200 OK` (satisfiable):

  ```json
  {
    "satisfiable": true,
    "assignment": {
      "linux": [
        { "name": "linux-build-01", "assignment": "required" },
        { "name": "linux-build-02", "assignment": "shape" }
      ],
      "macos": [{ "name": "macos-arm64-01", "assignment": "shape" }]
    }
  }
  ```

  Response `200 OK` (not satisfiable):

  ```json
  {
    "satisfiable": false,
    "unmet": [{ "os": "macos", "required": 1, "available": 0 }],
    "unavailableHosts": [
      { "name": "macos-arm64-01", "reason": "busy", "currentSession": "01HVZ..." }
    ]
  }
  ```

  Notes:
  - This endpoint does not reserve executors; it only checks availability.
  - Use this before `POST /api/v1/tasks` with `fleet.mode: "multiOs"` to pre-validate fleet requirements.

#### Manager Agent

Endpoints for querying the manager agent's online status and managing
communication channels (Slack, Discord, Email, Webhook) used for
notifications and task updates.

##### Manager Status

- `GET /api/v1/manager/status`

Response `200 OK`:

```json
{
  "online": true,
  "uptime": 3600,
  "version": "0.5.0",
  "workspaceMandate": {
    "ws_01JF8M2Q": {
      "state": "read",
      "categories": ["questions", "permissions"],
      "layers": ["db-workspace"]
    }
  },
  "evaluation": {
    "running": false,
    "reason": {
      "code": "manager_agent_not_installed",
      "agent": "codex",
      "message": "`manager.agent` names codex, whose CLI is not installed on this host; no item is evaluated"
    }
  }
}
```

`evaluation` says whether the evaluation scheduler runs
([Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler)).

When it does not, `reason` says why, the same reason the server logs
(operator decision, 2026-11-12): the operator sees it in the status, not
only in the log. `reason` is absent while `running` is `true`. `code` is one
of:

- `no_manager_agent`: `manager.agent` is not set and no `default-agents`
  entry is installed;
- `manager_agent_invalid`: `manager.agent` is not a spelling `--agent`
  accepts (operator decision, 2026-11-12, approving this code). ☐ Proposed,
  for the operator: also when the `[manager]` configuration cannot be read (a
  layer does not load, or sets `manager.agent` or `manager.model` to a value
  of the wrong type);
- `manager_agent_not_installed`: `manager.agent` names an agent whose CLI is
  not installed on this host (`agent` names it);
- ☐ Proposed, for the operator: `manager_session_unavailable`: the agent resolves (`agent` names it), but
  the server spawns no Manager session for it, or the server was started
  without a Manager configuration (the standalone server). Until spawning
  Manager sessions is wired
  ([Manager-Agent.md → The evaluation scheduler](../Manager-Agent.md#the-evaluation-scheduler),
  "What it decides with"), this is what a server whose `manager.agent`
  resolves reports.

`message` is the human-readable text the log carries.

`workspaceMandate` (approval: pending) says, for each workspace this server
runs a Manager for, whether it can read the Manager's mandate there
([Manager-Agent.md → The mandate and the consent rule](../Manager-Agent.md#the-mandate-and-the-consent-rule)).
It maps the workspace id to
`{ "state": "read", "categories": ["questions", "permissions"], "layers": ["db-workspace"] }`,
the categories and the `configured` layers that set them (`[]` when the
default applies), or to `{ "state": "unreadable", "reason": { "code", "layer",
"message" } }`. While it is `unreadable` the Manager decides nothing in that
workspace and every waiting item there goes to a person. `code` is
`mandate_layer_unreadable` (a layer that holds a part of the mandate does not
load or parse), `mandate_layer_unreachable` (a database layer cannot be
fetched), `mandate_enrollment_unverified` or `mandate_behavior_files_unreadable`.
It is not a conversation's `mandate` (`answer` or `enhance`).

##### Adopt a Seeded Baseline

- `POST /api/v1/manager/baseline`

The local daemon's Manager adopts a baseline conversation S that
`ah manager tui` seeded, and forks it at events
([Manager-Agent.md → The seed script](../Manager-Agent.md#the-seed-script);
[CLI/manager.md](../CLI/manager.md)).

Request:

```json
{
  "conversation": "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f",
  "stateDir": "<ah state>/manager-seed/4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f/feed",
  "workspaceRoot": "/home/op/m/manager",
  "launchConfig": { "workdir": "/home/op/dotfiles", "env": { "PATH": "/usr/bin" } }
}
```

Response `200 OK`: `{"adopted": "<S>", "replaced": "<the previously adopted S>" | null}`.

The route admits only a human UI credential (a GUI token or the WebUI
cookie) of an owner or admin of the server's own organization, since the
launch configuration chooses what the Manager's forks run. It refuses:

- `403 Forbidden`: another role, another organization, or an agent's session
  token;
- `409 Conflict`: the server runs no Manager (`AH_MANAGER_WORKSPACE_ROOT` is
  unset), or its Manager is for another workspace than `workspaceRoot`;
- `409 Conflict`: S's seed failed: the seed state the proxy keeps in
  `stateDir` says so, or cannot be read. S was never handed off, so no fork
  of it is made. _Approved 2026-12-06 by ZK (FM20 Follow-ups 3)._
- `400 Bad Request`: S is not a UUID, `stateDir` is not an absolute
  directory on this host, or `launchConfig` is unusable, names no `workdir`,
  or pins an executor.

##### Ask the Manager for a Loop Decision

The routes by which a `--loop smart` decision point reaches the server's
Manager (FM4; design decided 2026-12-21 under
Shared Design Principle 14, _Single Contract Ownership, Pragmatic Spec–Implementation Co-Evolution, and Familiar Conventions_ (`metacraft-dev-guidelines/policies/design-principles.md`): this section owns the contract, and the SDK and both loops link to it;
the transport is the long-running-operation shape described below; the
stateless fallback is the honest interim state for a server with no Manager)
([Long-Horizon-Task-Execution.md → Axis A](../Long-Horizon-Task-Execution.md#axis-a--the-rigiddynamic-spectrum-the-outer-loop);
[Manager-Agent.md](../Manager-Agent.md) FM-REQ25).

- `POST /api/v1/manager/loop-decisions`
- `GET /api/v1/manager/loop-decisions/{id}[?wait=<seconds, 0..30>]`

The loop sends the decision point and the prompt it rendered from the
situation's template. The server processes it as an event: an event fork of
its Manager, seeded from the journal and chosen as
[Manager-Agent.md → Event forks and their lifetime](../Manager-Agent.md#event-forks-and-their-lifetime-fm-req25)
says, with the journal duty after the prompt. The fork runs for
minutes, so the `POST` does not wait for it: it answers `202 Accepted` with
the decision's id at once, and the loop reads the outcome with the `GET`
(the long-running-operation shape of
[Google AIP-151](https://google.aip.dev/151) and
[RFC 9110 § 15.3.3](https://www.rfc-editor.org/rfc/rfc9110#section-15.3.3)). A
request held open for the whole fork would be cut by the proxies on a hub's
path, and a retry of it would start a second fork.

Request:

```json
{
  "situation": "heartbeat-decision",
  "prompt": "<the rendered Heartbeat-Decision.md>",
  "loop": { "plan": "milestones/<plan>.milestones.org", "milestone": "FM4", "iteration": 2 }
}
```

`situation` is `heartbeat-decision` or `answer-implementer-question`. `loop`
names the decision point and is required. `milestone` is any string that, with
the iteration, names one question: a loop that asks about several sessions in
one heartbeat extends it (the native driver sends
`<milestone>/<session>[/<request>]`), so each session is its own point.

**One decision per decision point.** The id is derived from the caller's
scope (below) and the decision point (`plan`, `milestone`, `iteration`,
`situation`), so the same point always gets the same id, as an
[`Idempotency-Key`](https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/)
would give it. A repeated `POST` with the same prompt (a retry after a lost
response, or a loop restarted at the same iteration that renders the same
prompt) answers `202` with the decision already running or made and starts no second fork. A
repeat that names a running or made decision's point with another prompt is
`422` with `code: "decision_point_mismatch"`: a decision point is decided once,
and a different prompt for it is a different question. Only an attempt that
`failed` is replaced: a `POST` for its point starts a new one, whatever its
prompt, since a retry renders its prompt again.

A decision, in the `POST`'s `202` and the `GET`'s `200`:

```json
{ "id": "ld-<32 hex>", "status": "running" | "decided" | "failed",
  "reply": "<the fork's reply text, once decided>",
  "code": "manager_failed", "detail": "<why, once failed>" }
```

The decision carries no session id: the decision id is the loop's handle, and
the Manager's fork session is internal to it (Manager decision, 2026-12-21).

The `GET` waits up to `wait` seconds (`0` to `30`, default `0`; a larger value
counts as `30`) while the
decision is `running`, and answers with its state when it changes or the wait
ends, as the other long-poll routes do. Both loops use their client's default
timeout: after 30 minutes without an outcome the client gives up, and the loop
treats that as a failed decision (below). A finished decision is kept for at
most an hour; the server keeps them in memory, since a restart ends the fork that
would make one. An unknown, expired or another scope's id is `404`.

**Who may ask.** The fork acts with the organization's consent, so a decision
is handed to the Manager only by a person whose organization role is owner,
admin or operator, with either of the two credentials a loop runs with:

- that person's REST credential (a single-user server's local caller is its
  owner);
- a TaskOrchestrationSDK token of an orchestrating role (`manager`,
  `supervisor`) whose signed role claim names that person's role
  ([Task-Orchestration-SDK.md → The role claim](../Task-Orchestration-SDK.md#authentication-and-scope)):
  the token `POST /tasks/{id}/sdk-token` mints for its caller (what `ah exec`
  gives its loop), or the one a task launch is given for the task's creator.

A plain member, a viewer, and a token whose role claim is another role or that
carries none (a token minted before the claim existed, or by a launch with no
person's role in hand) are answered `403 Forbidden` with
`code: "manager_not_permitted"`. A member reaches the Manager by no
credential: not its own, not a token minted for it, not its task's launch
token. That refusal is the loop's cue to decide with its stateless supervisor,
as for `no_manager` below, and the loop says once why (this account's role may
not use the server's Manager): a member's loop runs as it did before the
Manager handled loop decisions. Every other refusal stays a failure, and a
loop never falls back on a generic `401` or `403`: an SDK token of another
role, a token issued to an operation's execution (which may not steer
sessions; [Graph-Workflows.md](../Graph-Workflows.md) § Workflow runs), and an
agent's session token are `403 Forbidden` without that code.

The role is the signed claim's, never the request's: a role named in the body
is not read, and a token whose claim is edited fails its signature (`401`).

The caller's scope is the token's task, or the REST principal; a decision is
read only by the scope that asked for it, in the tenant that asked for it.

The `POST` also refuses:

- `409 Conflict` with `code: "no_manager"`: the server runs no Manager
  (`AH_MANAGER_WORKSPACE_ROOT` is unset), or could not start it (`detail`
  carries the reason `GET /api/v1/manager/status` reports). The loop then
  decides with its stateless supervisor, as it does with no server Manager at
  all, and says so once in its log;
- `400 Bad Request`: an unknown `situation`, an empty `prompt`, or no `loop`;
- `422 Unprocessable Entity` without a `code`: a body that lacks `situation` or
  `prompt`, or whose `loop` lacks one of its three fields;
- `413 Payload Too Large`: a body over 256 KiB;
- `429 Too Many Requests` with `code: "tenant_decisions_full"`: the caller's
  organization already runs 128 decisions. Each new decision point is a new
  Manager fork, so one organization's decisions are bounded on their own; an
  organization at its bound refuses only its own new decisions, and a repeat
  of a running decision is still answered. The loop treats it as a failed
  decision (below);
- `503 Service Unavailable`: the server keeps 4096 decisions and every one of
  them is running.

A decision whose fork fails or makes no decision is `failed` with
`code: "manager_failed"`, and so is one whose fork has not finished within an
hour or ended without a decision, so a decision never holds its
organization's running place for good. A failed decision takes each
loop's existing failure path: the native driver logs it and goes on without
the rest of that heartbeat, and the `ah-lib` loop ends its run with the error. It is never a
fallback to the stateless supervisor: the
fallback is only for a server with no Manager (`409 no_manager`) and for a
caller who may not use it (`403 manager_not_permitted`).

##### List Channels

- `GET /api/v1/manager/channels`

Response `200 OK`:

```json
[
  {
    "id": "ch-01HVZ...",
    "type": "slack",
    "name": "Engineering Slack",
    "enabled": true,
    "config": {
      "webhook_url": "https://hooks.slack.com/services/...",
      "channel_name": "#dev-agents"
    },
    "lastUsed": "2026-04-22T10:30:00Z",
    "status": "connected"
  }
]
```

##### Create Channel

- `POST /api/v1/manager/channels`

Registers a new communication channel. The `config` object varies by `type`:

- **slack**: `webhook_url` (string, required), `bot_token` (string, optional), `channel_name` (string, required)
- **discord**: `webhook_url` (string, required), `server_id` (string, optional)
- **email**: `smtp_host` (string, required), `smtp_port` (string, required), `from_address` (string, required), `to_addresses` (string, required, comma-separated)
- **webhook**: `url` (string, required), `secret` (string, optional), `method` (string, optional, defaults to `"POST"`)

Request:

```json
{
  "type": "slack",
  "name": "Engineering Slack",
  "config": {
    "webhook_url": "https://hooks.slack.com/services/T00/B00/xxx",
    "bot_token": "xoxb-...",
    "channel_name": "#dev-agents"
  }
}
```

Response `201 Created`:

```json
{
  "id": "ch-01HVZ...",
  "type": "slack",
  "name": "Engineering Slack",
  "enabled": true,
  "config": {
    "webhook_url": "https://hooks.slack.com/services/T00/B00/xxx",
    "channel_name": "#dev-agents"
  },
  "status": "connected"
}
```

Note: Sensitive values (e.g., `bot_token`) are redacted in responses.

##### Get Channel

- `GET /api/v1/manager/channels/:id`

Response `200 OK`: Same shape as a single item in the list response.

##### Update Channel

- `PATCH /api/v1/manager/channels/:id`

Request (all fields optional):

```json
{
  "enabled": false,
  "config": {
    "channel_name": "#dev-alerts"
  }
}
```

Response `200 OK`: Updated channel object.

##### Delete Channel

- `DELETE /api/v1/manager/channels/:id`

Response `204 No Content`.

##### Test Channel

- `POST /api/v1/manager/channels/:id/test`

Sends a test message through the channel to verify connectivity.

Response `200 OK`:

```json
{
  "success": true,
  "message": "Test message delivered successfully"
}
```

On failure:

```json
{
  "success": false,
  "message": "Connection refused: invalid webhook URL"
}
```

##### Manager Voice Descriptors

- `GET /api/v1/manager/voice-descriptors`

Returns deterministic REST metadata that mirrors MCP-style resources, prompts,
and tools for the manager voice orchestration surface. This is descriptor
metadata for future MCP and UI wiring, not a standalone MCP server, and it does
not look up tasks, initialize model/audio backends, mutate calls/sessions, or
include private user context.

Response `200 OK`:

```json
{
  "schemaVersion": "manager-voice-descriptors.v1",
  "transport": "rest",
  "resources": [
    {
      "id": "manager.context_snapshot",
      "name": "Manager Context Snapshot",
      "uriTemplate": "ah://manager/context-snapshot{?source,workspaceId,projectId,taskId,sessionId}",
      "description": "Policy-filtered manager context snapshot with stable resource URIs and redaction metadata.",
      "source": "rest",
      "consentRequired": false
    }
  ],
  "prompts": [
    {
      "id": "manager.voice.live_responder",
      "name": "Live Manager Voice Responder",
      "description": "Template for brief spoken replies, interruption handling, delegation, and consent-aware synthesis.",
      "arguments": ["callId", "source", "locale", "contextResourceUris"],
      "userControlled": true
    }
  ],
  "tools": [
    {
      "id": "manager.intervention.pause_task",
      "name": "Pause Task Via Consented Intervention",
      "method": "POST",
      "path": "/api/v1/manager/thinking-assistants/{assistantId}/interventions",
      "description": "Apply a consented pauseTask intervention to a task through the task pause lifecycle.",
      "readOnly": false,
      "mutating": true,
      "consentRequired": true,
      "resourceUriScopes": ["ah://tasks/{taskId}"]
    }
  ]
}
```

##### Manager Context and Thinking Assistants

- `GET /api/v1/manager/context-snapshot`

Returns policy-filtered manager context metadata for the current surface. Query
parameters include `source`, `workspaceId`, `projectId`, `taskId`,
`sessionId`, WebUI focus fields, Telegram/thread fields, desktop focus fields,
and consent gates such as `allowScreenContext` and `allowChannelHistory`.

- `POST /api/v1/manager/thinking-assistants`
- `GET /api/v1/manager/thinking-assistants/{assistantId}`
- `POST /api/v1/manager/thinking-assistants/{assistantId}/reports`
- `POST /api/v1/manager/thinking-assistants/{assistantId}/interventions`

Thinking assistants are bounded background helpers for a live manager voice call.
The spawn request includes `callId`, `objective`, optional `taskId`,
`deadlineMs`, `reportCadenceMs`, context/memory file names, read-only mode, tool
permissions, resource permissions, consent scope, and standing authorizations.
Reports carry short status/findings/blocker summaries and may persist context
updates. Interventions record consent-aware proposed actions; consented
`pauseTask` interventions call the task pause lifecycle.

##### Push subscriptions

_Approved 2026-12-03 by ZK (Phone-PWA PHN-M2, relayed by voice-mgr)._
The routes a phone uses to receive Web Push. They are specified, with their
authentication, errors and storage, in
[Notification-Routing.md § Push subscriptions](../Notification-Routing.md#push-subscriptions);
this list only names them, so that a client can find them here.

- `GET /api/v1/push/vapid-public-key` — the hub's VAPID public key
  ([RFC 8292](https://www.rfc-editor.org/rfc/rfc8292)), which the browser's
  `PushManager.subscribe` takes as `applicationServerKey`.
- `POST /api/v1/push/subscriptions` — register the browser's subscription
  (`{ endpoint, keys: { p256dh, auth }, device_id, device_label, platform }`)
  for the caller; `201 { id }`, or `200` with the same id for an endpoint
  already registered.
- `GET /api/v1/push/subscriptions` — the caller's subscribed devices, keys never
  included.
- `DELETE /api/v1/push/subscriptions/{id}` — unsubscribe a device; `204`.
- `POST /api/v1/push/subscriptions/{id}/test` — send that device a test push;
  `202 { status }`.

##### Voice Input, TTS, and Calls

- `POST /api/v1/voice/transcriptions` — transcribe raw WAV bytes (`audio/wav` or `audio/x-wav`).
- `POST /api/v1/voice/transcriptions/json` — transcribe `{ "audioBase64": "...", "contentType": "audio/wav" }`. Optional fields: `promptContext`, the identifiers for the ASR prompt ([Voice Transcription](../Voice-Transcription.md)); `gaze`, semantic gaze records for the utterance's span, per [Eye Tracking](../Eye-Tracking.md) (raw coordinates are refused), with `gazeContext` (`{ "session": "...", "page": "..." }`), the session and page they were captured on, against which each record's `ref` is resolved, required when `gaze` is given (a request with a record that is refused, per [Eye Tracking → The gaze record](../Eye-Tracking.md#the-gaze-record), is answered `400`, its Problem+JSON naming the refused record's index in `gaze` and the reason code; approved 2026-12-07 by ZK, VUC milestones-to-specs); `readBack: true`, which returns a `ReadBack` ([Voice Read-Back](../Voice-Read-Back.md)) instead of a bare transcript.
- `POST /api/v1/voice/readbacks/{readBackId}/answer` — an utterance or text answering a pending read-back; returns the amended read-back, or the commit.
- `POST /api/v1/voice/readbacks/{readBackId}/confirm` — OK, with the committed text; returns the destination's id: a session message, a task or a draft ([Voice Dictation Intents](../Voice-Dictation-Intents.md#what-ok-commits)).
- `GET /api/v1/voice/tts/backends` — list configured TTS engines, voices, availability, and the default engine.
- `POST /api/v1/voice/tts/preview` — synthesize a short preview with `backendId`, optional `voiceId`, `text`, and `sampleRateHz`; returns base64 WAV audio plus metadata.
- `POST /api/v1/voice/always-on` — start a VAD-backed always-on stream and return `streamId` plus sequencing/VAD settings.
- `POST /api/v1/voice/always-on/{streamId}/chunks` — push WAV chunks as raw bytes or JSON base64; returns accepted sequence, VAD segments, and any transcriptions.
- `DELETE /api/v1/voice/always-on/{streamId}` — finalize and remove an always-on stream.
- `POST /api/v1/voice/calls` — start a persistent manager voice call, for the call request or urgent call it answers, with source/context/consent metadata, VAD options, leader phrase options, TTS options, optional scripted replies, and timeout policy.
- `GET /api/v1/voice/calls/{callId}/context` — return live call context metadata for manager orchestration.
- `POST /api/v1/voice/calls/{callId}/reconnect` — resume a persistent call and return recent events plus sequencing state.
- `POST /api/v1/voice/calls/{callId}/chunks` — push a user audio turn and receive user-turn, assistant-audio, and ended events.
- `POST /api/v1/voice/notes` — upload a rough note ([Communication Channels](../Communication-Channels.md#rough-notes)) as `audio/wav` (at most 16 MiB), with headers `X-AH-Note-Id` (the client's UUID; a repeated upload with the same id returns the existing note, `200`, without transcribing it again), `X-AH-Captured-At` (RFC 3339), `X-AH-Surface` (letters, digits, `-`, `_`) and, optionally, `X-AH-Note-Context` (the page or session in focus); returns `201 { id, status }`. A note whose transcription fails is still kept, with `transcription_error`, since the phone deletes its copy on the acknowledgement. _Approved 2026-12-07 by ZK (mobile-pwa, unreviewed_note inbox item):_ the hub keeps the uploading user with the note, a repeated id is the existing note only for that user, and another user's upload with an id the hub holds is refused with `409 Conflict`.
- `GET /api/v1/voice/notes?status=unreviewed|reviewed|all` — list the caller's own note drafts (default `unreviewed`), oldest first, as `{ notes: [...] }`: `id`, `captured_at`, `received_at`, `surface`, `context`, `transcript` (redacted; `null` when transcription failed), `transcription_error`, `redactions` (how many secrets were removed), `status`, `audio_kept`. _The upload's repeat status, size limit and context header, and the listing's shape and extra fields: approved 2026-12-01 by ZK (mobile-pwa approvals, relayed by voice-mgr)._ _Approved 2026-12-10 by ZK (mobile-pwa: serverOrigin, caller-own notes, notes as drafts)._ Notes are drafts ([Communication Channels → Rough Notes](../Communication-Channels.md#rough-notes) "Ownership"): the listing holds only the notes the hub kept with the caller as their uploading user, the notes the caller's inbox lists; on a single-user hub, every note. `owner=<user id>` lists that member's notes instead, for an organization operator (the member's profile uses it); another caller naming another member is refused with `403 Forbidden`. Not built yet: the `owner` filter.
- `GET /api/v1/voice/notes/{noteId}/audio` — the note's audio, while it is kept.
- `DELETE /api/v1/voice/notes/{noteId}` — delete a note and its audio.
- `POST /api/v1/voice/notes/distil` — `{ note_ids? }`, distil the unreviewed (or the named) notes; returns `202 { request_id }` ([Voice Dictation Intents](../Voice-Dictation-Intents.md#distilling-notes)).
- _Approved 2026-12-10 by ZK (mobile-pwa: serverOrigin, caller-own notes, notes as drafts)._ Notes are drafts ([Communication Channels → Rough Notes](../Communication-Channels.md#rough-notes) "Ownership"): a route that names a note acts on the caller's own notes, resolved as the listing resolves them. The audio route also serves an organization operator another member's note (not built yet). A note the caller does not reach is answered `404 Not Found`, as if it did not exist. An operator's delete of another member's note is refused with `403 Forbidden`. A distil names only the caller's notes: one that names another user's note is refused with `404 Not Found`, and one that names none distils the caller's unreviewed notes. The proposals of a distil are its caller's, and only the caller lists, accepts, edits or drops them. On a hub with users, a credential that names no user (a service or fleet token) has no notes: its listing is empty, a route that names a note answers `404`, and its upload is refused with `403 Forbidden`. A note stored before the hub kept its user has no owner there. It waits, `placement_pending`, for an organization owner to place it, as [Organizations-and-Teams.md § Resource Ownership](../Organizations-and-Teams.md#resource-ownership) says of a row with no recorded creator. Until then it is listed to no one, no route reaches it, and retention deletes its audio as for any note.
- `POST /api/v1/voice/notes/proposals` — the Manager hands over the proposals of a distil request: `{ request_id, proposals: [{ intent, note_ids, rationale }] }` ([Manager-Agent.md → Distilling voice notes](../Manager-Agent.md#distilling-voice-notes); approved 2026-12-04 by ZK).
- `GET /api/v1/voice/notes/proposals`, `POST /api/v1/voice/notes/proposals/{proposalId}/accept`, `POST /api/v1/voice/notes/proposals/{proposalId}/drop`, `PATCH /api/v1/voice/notes/proposals/{proposalId}` — review the proposals; accept returns the committed id as [What OK Commits](../Voice-Dictation-Intents.md#what-ok-commits) says.

_Approved 2026-11-27 by ZK (the phone proposal, rough notes)._

- `DELETE /api/v1/voice/calls/{callId}` — finalize a persistent call and return final events.
- `POST /api/v1/manager/call-requests` — publish a call request with its brief and questions, and optionally the talker's `summary` of the brief, its `identifiers` (the call's STT prompt) and its `origin`, the conversation or session that raises it (`{ "conversation": "<id>" }` or `{ "session": "<id>" }`), where a confirmed verdict is relayed; an origin conversation that is not the caller's, or an origin naming neither or both, is `422`; returns a request id ([Voice-Channel.md → The Prepared Call](../Voice-Channel.md#the-prepared-call)).
- `GET /api/v1/manager/call-requests/{requestId}/brief` — the call brief as a context resource.
- `POST /api/v1/manager/call-requests/{requestId}/accept` — accept a call request; opens the call. The body names the answering surface, with its capabilities ([Voice-Channel.md → Surface capabilities](../Voice-Channel.md#surface-capabilities)): `{ "surface": { "id": "...", "label": "Firefox on Linux", "kind": "browser", "mic": true, "speaker": true, "screen": "desktop", "inputs": ["keyboard", "pointer"], "shared": false } }`; the response gives the call's `callId`. Only the first response to a ringing call request or urgent call wins: a later one gets `409` with the outcome and the surface that gave it.
- `POST /api/v1/manager/call-requests/{requestId}/decline` — decline it, with an optional "later". It names the surface, as accept does.
- `POST /api/v1/manager/urgent-call-proposals` — a session proposes an urgent call; the Manager decides ([Voice-Channel.md → Urgent Calls](../Voice-Channel.md#urgent-calls)).
- `POST /api/v1/manager/urgent-calls` — the Manager places an urgent call with its reason, urgency and brief, and optionally the talker's `summary`, the `identifiers` and the `origin`, as for a call request; refused over budget.
- `POST /api/v1/manager/urgent-calls/{callId}/respond` — `answer`, `decline`, `later` or `text_me`, naming the surface; the first response wins, as for a call request.
- ☐ On a hub with users a member has at most 4 answered calls open at a time in an organization, over all their devices and teams. An organization has at most 32, and on a single-user hub only that limit holds, since its one user may be a whole household. With no room left, answering another ring is `429` with the reason, and the ring goes on: it can be declined, answered once a call has ended, or answered by somebody who has room. A call is open until its conversation ends, so one whose verdict is still being written or confirmed does not count. The inbox voice mode's call counts, but starting the mode is never refused for these limits. Credentials that name no user count as one member. _Approved 2026-12-27 by the principles council (q-20261226T013713-13c590)._
- The response routes of call requests and urgent calls accept the user's session cookie from a service worker's same-origin `fetch`, so a notification's Decline, Later and Text me instead need no window. An answer needs the page, which opens the microphone ([WebUI-PRD.md → WCALL-REQ3](../WebUI-PRD.md#wcall-req3-the-microphone-is-asked-on-answer-notifications-from-the-settings-statusproposed)).
- `GET /api/v1/voice/rings` — the user's call requests and urgent calls that are ringing now, each with its kind, title, situation, reason and Why now (urgent), first question, `ringEndsAt`, whether the call engine is ready (`engineReady`) and whether the call's opening is prepared (`openingReady`: its words and audio are made, and play the instant the call is answered; false while it is made, when it failed, and for a talker that opens live) ([WebUI-PRD.md → Incoming Calls](../WebUI-PRD.md#incoming-calls)).
- `GET /api/v1/voice/rings/events` — Server-Sent Events: `ring_started` (the ring, as listed above), `ring_updated` (the engine's preparing/ready state, and the opening's) and `ring_ended` (`outcome`: `answered`, `declined`, `later`, `text_me` or `unanswered`, and the surface that gave it), and ✓ `display` (`callId`, `title`, `surface`: a call to show on that surface, see `POST /api/v1/voice/calls/{callId}/display`). On connect it first sends `ring_started` for every ring still ringing. A keep-alive comment every 15 s. `?surface=<id>` names the subscribing surface, declared before with `PUT /api/v1/voice/surfaces/{surfaceId}`, and refreshes when it was last seen. A ring ends on every subscriber within 1 s of its first response. The `display` event: _approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 5)._
- `GET /api/v1/voice/calls/{callId}/events` — Server-Sent Events of an answered call: `state`, `transcript` (`role`, `turn`, `text`, and ☐ for a voice app with characters the speaking `character`, [Voice-Apps.md → Characters](../Voice-Apps.md#characters); _Approved 2026-12-12 by ZK (VA-I8 segment tags)_), `assistant` (a question asked, then `finding`, `nothing` or `failed`, with seconds; `reported` when a finding is handed to the talker), `timing` (each with `what`; `first_audio` is the hub's own measure, from the answer reaching the engine to the call's first audio reaching the surface, with `prepared`: whether the opening was prepared), `readback`, `decision` (with its `source`: the thinking assistant, or a yes to the talker's read-back), `open`, `item` and `item_done` (the inbox voice mode), `ended` (`reason`) and `verdict` (its number, state, text and, when the assistant named one, its `confidence`: `{ "level": "high" | "medium" | "low", "turns": [2, 4] }`, the turns it cites; a decision the user delegated is `delegated`). On connect it replays the call's events so far.
- `GET /api/v1/voice/calls/{callId}/media` — WebSocket upgrade, for the surface that answered only: binary frames of PCM16 mono audio, 16 kHz from the surface and 24 kHz to it, 20 ms each; text frames only for diagnostics (`ping`, `player_stats`). Refused before the answer and for any other surface. Closing it ends the call (`client_closed`).
- `POST /api/v1/voice/calls/{callId}/hangup` — the user hangs up (`user_requested`).
- ☐ `POST /api/v1/voice/calls/{callId}/microphone` — `{ "muted": true | false }`: mute or unmute the microphone of the surface that carries the call's audio, from that surface or from a companion display. The hub keeps the state and sends it as a `microphone` event (`muted`) on the call's event stream, which replays it on connect. The audio surface applies it to its microphone, and every page shows it. The audio surface sends its own mute and unmute this way too, so all of them agree. Refused: `404` for an unknown call or one that is over, `422` for a body without a boolean `muted`. The response is `202`, since the hub cannot know that the audio surface applied it. _Approved 2026-12-17 by ZK (large-screen Mute and Hang up; large-screen call controls, [WebUI-PRD.md → WCALL-REQ9](../WebUI-PRD.md#wcall-req9-a-large-screen-mode-readable-across-the-room-statusproposed))._
- `GET /api/v1/voice/calls/{callId}/verdicts` — the call's verdicts (one, or one per item of an inbox voice mode call), each with its number `n` (the item's; 1 for a call's one verdict), its text and its state (`to_confirm`, `confirmed`, `discarded`, `delegated`, or `failed` when the call engine could not write it, with its `error`; a failed verdict has nothing to confirm). The call's `verdict` event carries the same, again on each change.
- `POST /api/v1/voice/calls/{callId}/verdicts/{n}` — `{ "action": "confirm" | "discard", "text"?: "..." }`; `confirm` with `text` confirms the edited verdict. The Manager relays a confirmed verdict ([Voice-Channel.md → The Prepared Call](../Voice-Channel.md#the-prepared-call)): to the call's `origin`, as a Manager turn in an origin conversation, or to an origin session's owning manager; with no origin it stays in the call's record. A second confirm, or a second discard, is a no-op; deciding a verdict the other way, or answering a failed one, is `409`; an unknown call or number is `404`. Each change reaches the call engine (`verdict_answer`), which keeps it in the call's record.
- ☐ The hub ends a call itself when its call engine does not. A call hung up before its audio connected is over at once. After any other hang-up the hub waits 10 seconds for the engine to end the call, and then ends it with the hang-up's reason. A call has ended once its `ended` event is sent, and so has the inbox voice mode of an inbox call: its member can start the mode again at once. The event stream stays open for verdicts until the engine has no more to say, and at most 5 minutes after `ended` or the last verdict. A call engine that takes no frame for 10 seconds counts as lost, and its call ends then. A verdict can still be confirmed or discarded after the stream has closed, as long as the hub keeps the call; the change then no longer reaches the call engine. _Approved 2026-12-27 by the principles council (q-20261226T013713-13c590)._
- `POST /api/v1/voice/inbox-mode` — start the inbox voice mode, naming the surface; returns the call's `callId`. `DELETE /api/v1/voice/inbox-mode` ends it at once ([Voice-Channel.md → The Inbox Voice Mode](../Voice-Channel.md#the-inbox-voice-mode)). Starting the mode raises the Manager event `inbox_item_brief_needed` for the first item, and each item becoming current raises it for the next ([Manager-Agent.md → FM-REQ25](../Manager-Agent.md#fm-req25-events-are-processed-by-short-lived-event-forks-seeded-from-the-journal-how-long-a-fork-lives-is-a-knob---loop-smart)); the hub asks the Manager by that event, not by a REST call (_Approved 2026-12-17 by ZK (inbox voice brief event and toggle)._).
- `GET /api/v1/manager/inbox-items/{itemId}/brief` — the brief the Manager wrote for an inbox item, as a context resource in the call brief's template, as `GET /api/v1/manager/call-requests/{requestId}/brief` is for a call request. It carries the `item_revision` it describes and when it was written. `404` while no brief is written (_Approved 2026-12-17 by ZK (inbox voice brief event and toggle)._).
- ☐ The hub keeps an item's brief for a day at most, and at most 64 briefs of one member, the newest ones. After that the answer is `404` again, until a later call of the inbox voice mode comes to the item and asks the Manager for a new one. _Approved 2026-12-27 by the principles council (q-20261226T013713-13c590)._
- `POST /api/v1/voice/inbox-mode/next`, `/back` and `/skip` — the inbox voice mode's commands ([Voice-Channel.md → Moving between items](../Voice-Channel.md#moving-between-items)), from any of the call's surfaces, naming it.
- `POST /api/v1/voice/calls/{callId}/display` — `{ "surface": "<id>" }`: show the call on that surface as its companion display; the surface's page opens `/calls/{callId}?display=large` ([Voice-Channel.md → Surface capabilities](../Voice-Channel.md#surface-capabilities)). ✓ The hub tells the surface with a `display` event on the user's ring stream (`callId`, `title`, `surface`). A page subscribed as that surface (`?surface=<id>`) opens the call; every other page ignores it, and a surface that is not subscribed when it is sent does not get it later. Refused: `404` for an unknown call or one that is over; `422` for a surface the hub does not know, one declared with `screen: "none"`, or the surface that carries the call's audio. The response is `202`, since the hub cannot know that the page opened. _Approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 5)._
- `PUT /api/v1/voice/surfaces/{surfaceId}` — declare or correct a surface (`label`, capabilities); a capability left out keeps the one declared before, and a body `id` other than the path's is `422`, as is a `kind`, `screen` or input outside the lists of [Voice-Channel.md → Surface capabilities](../Voice-Channel.md#surface-capabilities). `GET /api/v1/voice/surfaces` lists the user's, the one seen last first, each with `lastSeenAt` and ✓ `online` (a page is subscribed to the ring stream as that surface now, [Voice-Channel.md → Surface capabilities](../Voice-Channel.md#surface-capabilities); _Approved 2026-12-12 by ZK (online surfaces)_). A response to a ring declares its surface the same way.
- ☐ `GET /api/v1/voice/surfaces/{surfaceId}/display` — for a page that polls instead of subscribing to the ring stream ([WebUI-PRD.md → WCALL-REQ9](../WebUI-PRD.md#wcall-req9-a-large-screen-mode-readable-across-the-room-statusproposed), the display-only page): the call shown on that surface now, `{ "callId", "title" }`, or `204` when there is none. The hub keeps the latest `POST /voice/calls/{callId}/display` for each surface until that call is over. A poll counts the surface online for 10 s after it ([Voice-Channel.md → Surface capabilities](../Voice-Channel.md#surface-capabilities)). `404` for a surface the hub does not know. _Approved 2026-12-17 by ZK (old-TV display page)._
- ☐ `GET /api/v1/voice/calls/{callId}/events` with `Accept: application/json` — the same events as the stream, for a page that polls: `{ "events": [...], "next": <n> }`, every event so far, or with `?after=<n>` only those after the `next` an earlier poll returned. _Approved 2026-12-17 by ZK (old-TV display page)._
- Voice endpoints ([Voice-Apps.md → Pairing and signed requests](../Voice-Apps.md#pairing-and-signed-requests)). _Approved 2026-12-12 by ZK (VA-I1 pairing and signed requests)._
  - A server not configured for a single user answers `404 { "error", "code": "voice_endpoints_not_served" }` on every one of these routes ([Voice-Apps.md → Pairing and signed requests](../Voice-Apps.md#pairing-and-signed-requests), "Which hubs"). _Proposed 2026-12-25, pending approval._
  - ☐ _Approved 2026-12-27 by ZK (tui answer)._ A refused signed request is `401 { "error", "code" }`: `code` is `malformed`, `stale`, `not_paired`, `bad_signature` or `replayed` ([Voice-Apps.md → Pairing and signed requests](../Voice-Apps.md#pairing-and-signed-requests)), and `error` is text for a person. Only `not_paired` means the endpoint should pair again. An unreadable registry is `500`. The id that signs is the one in the path: the pairing id for `GET .../pairings/{pairingId}`, the endpoint id on every other route. `POST .../pairings` has no id in its path: it signs as the key it sends, `X-AH-Endpoint` equal to the `publicKey` in its body, else `bad_signature`; it is never `not_paired`. `GET /api/v1/voice/endpoints/{endpointId}/config` also returns `"terminals": { "screen_off_secs", "stay_on" }`, which its `configVersion` covers ([Voice-Apps.md → Endpoint configuration](../Voice-Apps.md#endpoint-configuration)).
  - `POST /api/v1/voice/endpoints/pairings` — an unpaired endpoint starts pairing: `{ "deviceName", "publicKey", "surface", "nonce" }` (the key and nonce base64url); returns `201 { "pairingId", "hubNonce", "expiresAt" }`. No user session: it is limited per source address, and refused (`429`) beyond 5 waiting from that address. ☐ _Approved 2026-12-27 by ZK (tui answer):_ it is signed with the key it sends, `X-AH-Endpoint` carrying that public key in base64url, the same value as `publicKey`; for a key already paired it returns `200 { "endpointId" }` in place of the `409`; a signature that does not verify is `401` `bad_signature`, for a paired key and an unknown one alike.
  - `GET /api/v1/voice/endpoints/pairings/{pairingId}` — the endpoint asks about its pairing, signed with the key it named: `{ "state": "pending" | "paired" | "cancelled", "endpointId"? }`.
  - `GET /api/v1/voice/endpoints/pairings` — the hub's waiting pairings, for any user allowed to pair endpoints, on a trusted device: id, device name, surface, expiry. The code is never returned.
  - `POST /api/v1/voice/endpoints/pairings/{pairingId}/confirm` — `{ "code", "room" }`; `201` with the endpoint, `422` for a wrong code (the third cancels the pairing), `410` once it has expired or been cancelled.
  - `DELETE /api/v1/voice/endpoints/pairings/{pairingId}` — cancel a waiting pairing.
  - `GET /api/v1/voice/endpoints` — the registry: `endpointId`, device name, room, surface, `pairedAt`, `lastSeenAt`. `PATCH /api/v1/voice/endpoints/{endpointId}` changes the `room`; `DELETE` revokes its key.
  - ☐ _Approved 2026-12-27 by ZK (tui answer)._ `GET /api/v1/voice/endpoints/hub-link` — for "Add a device", to the same users as the waiting pairings: `{ "links": ["https://<host>[:<port>]#fp=<sha256>" | "https://<host>[:<port>]#public", ...], "caFingerprint": "<hex>" | null }`. One link per DNS name and IP address of the certificate the hub serves, on the port it serves TLS on (the port is omitted when it is 443). Loopback names and addresses are left out. Each link ends with `#fp=<sha256>` or `#public` ([Voice-Apps.md → The hub's certificate](../Voice-Apps.md#pairing-and-signed-requests)): `#fp=` with the fingerprint of the hub's own CA for `tls_mode = "internal-ca"`; `#public` for an ACME certificate; for a certificate the operator supplied, `#fp=` with the fingerprint of the last certificate in the chain the hub serves when that certificate is self-signed, and `#public` otherwise. A `#public` link is given only for a DNS name, never for an IP address. `caFingerprint` is that fingerprint (SHA-256 SPKI, 64 lower-case hex digits), or `null` for `#public`. `links` is empty when the hub serves no https, and the page then says that no device can pair with it ([Voice-Apps.md → The hub's certificate](../Voice-Apps.md#pairing-and-signed-requests)). `404 voice_endpoints_not_served` as on the other routes.
  - An endpoint's own requests carry `X-AH-Endpoint`, `X-AH-Timestamp` (RFC 3339), `X-AH-Nonce` and `X-AH-Signature` (base64url); a missing, wrong, stale or repeated signature, or an unpaired key, is `401`.
  - ☐ _Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)._ The endpoint's own routes after pairing, each signed as the path's `endpointId` (any other signer is `401`), and exempt from user authentication like the pairing status request:
    - `POST /api/v1/voice/endpoints/{endpointId}/heartbeat` — the 30 s beat of [Voice-Apps.md → Health](../Voice-Apps.md#health), with the body named there (camelCase JSON; unknown fields, a `powerLog` of more than 1440 samples, and texts beyond the bounds named there, are `422`). Returns `200 { "configVersion" }`. The registry (`GET /api/v1/voice/endpoints`) shows each endpoint's latest beat as `heartbeat` and its notes as `notes`.
    - `POST /api/v1/voice/endpoints/{endpointId}/segments?segment=&chunk=&start=&final=` — one chunk of a VAD-forward speech segment ([Voice-Apps.md → Endpoints too slow for a spotter](../Voice-Apps.md#endpoints-too-slow-for-a-spotter)), `Content-Type: application/octet-stream`, 16-bit little-endian PCM at 16 kHz mono, at most 5 s. Returns `202`. Refused: `409` for a chunk that is not the next of its segment, or an endpoint not in `vad-forward`; `413` over 5 s; `422` for a malformed query or an odd byte count. A chunk that starts before the audio held of its segment is `409`; the ring keeps at most 30 s of samples, each for at most 30 s after the hub received it. The registry shows each endpoint's ring as `ring: { "segments", "heldMs" }`, never its audio.
    - `POST /api/v1/voice/endpoints/{endpointId}/excerpts?segment=&start=&level=&hit=` — one excerpt after the endpoint's own spotter's hit ([Voice-Apps.md → The rolling buffer](../Voice-Apps.md#the-rolling-buffer)), `Content-Type: application/octet-stream`, 16-bit little-endian PCM at 16 kHz mono, at most 30 s (960000 bytes). `hit` is given 1 to 16 times, each `<offsetMs>:<score>:<trigger>`. Returns `202 { "excerptId" }` before any verdict. Refused: `409` for a `segment` and `start` the hub already holds, or an endpoint in `vad-forward`; `413` over 30 s; `422` for an unknown, missing or malformed parameter, an empty body or an odd byte count, or a hit outside the audio; `429` while 4 excerpts of the endpoint are undecided.
    - `GET /api/v1/voice/endpoints/{endpointId}/config` — `{ "configVersion", "entry" }`, the endpoint's own entry in `voice-endpoints.toml` ([Voice-Apps.md → Endpoint configuration](../Voice-Apps.md#endpoint-configuration)); `422` `{ "code": "config_unreadable" }` when the file cannot be parsed; the reason goes to the hub's log only.
- `GET /api/v1/voice/call-records?since=…` — the user's calls, call requests and urgent calls alike, with their outcomes, durations, decisions and verdict states, from the records the hub keeps across restarts. ✓ `{ "records": [...] }`, newest first, at most 500, each with `recordId` (the call request's or urgent call's id), `kind` (`call_request` or `urgent_call`), `title`, `callId` (the call an answer opened), `outcome` (as `ring_ended`'s; null while it rings), `answeredOn` (the label of the surface that gave it), `endReason` (why the answered call ended), `origin`, `decisions` (as the call's `decision` events), `verdicts` (`n`, `state`, `text`, `confidence`), `transcript` (each spoken turn's `role`, `turn` and `text`, at most 2000), `brief`, `rangAt`, `answeredAt` and `endedAt` (RFC 3339; a duration is the difference), `situation`, and an urgent call's `reason`, `urgency`, `whyNow` and `urgentMark` (`yes`, `no` or null). `since` (RFC 3339) keeps the records that rang at or after it. A verdict answered after the hub forgot its call is not recorded.
- `POST /api/v1/manager/urgent-calls/{callId}/mark` — the user's "was this urgent?" mark, yes or no. ✓ `{ "mark": "yes" | "no" }`; the response gives the record's `recordId` and `urgentMark`. A later mark replaces it. `404` for an unknown call or a call request, `422` for any other value.
- `GET /api/v1/manager/urgent-calls?since=…` — the urgent-call records. ✓ As `GET /api/v1/voice/call-records`, urgent calls only.

_`origin` on call requests and urgent calls, the relay of a confirmed verdict to it, and the call records kept across restarts: approved 2026-12-05 by ZK (call-surfaces q8)._

_The rings, the first response winning, the service-worker responses, the call's
event stream and media socket, hang-up, the verdicts, the inbox voice mode and the
call records: approved 2026-11-27 by ZK (call-surfaces question 1, D1)._

_The prepared opening's `openingReady`, its share of `ring_updated`, and the call's
`first_audio` timing with `prepared`: approved 2026-11-28 by ZK
(call-demo question 17, A2)._

_The talker's `summary` and `identifiers`, the events' `reported`, `source`, text and
confidence, the surface's capabilities, the inbox voice mode's commands, the companion
display and the surfaces: approved 2026-11-30 by ZK (call-surfaces q4)._

Voice audio endpoints currently accept WAV input. Chunk uploads support raw WAV
with sequence headers or JSON base64 payloads. Responses include audio hashes and
artifact ids so clients can correlate REST turns with persisted voice artifacts.

##### Manager SDK Notifications

- `POST /api/v1/manager/notifications`

Task-scoped Manager SDK endpoint. Requires `Authorization: AhSdkToken <token>`.
The server resolves the active communication channel and returns whether the
notification was delivered.

Request:

```json
{
  "category": "status",
  "urgency": "low",
  "title": "M19 status",
  "body": "Planning loop iteration completed",
  "links": [{ "label": "Task", "href": "agent-harbor://tasks/t-123" }]
}
```

Response `200 OK`:

```json
{
  "id": "msg-01HVZ...",
  "delivered": true,
  "error": null
}
```

<a id="requirement-ledger-and-manager-conversations"></a>

Decided (operator, 2026-11-18; amended for the operator's decisions of 2026-11-19;
shapes by ux-ledger). The REST surface of
[Manager-Agent.md → The Requirements Ledger](../Manager-Agent.md#the-requirements-ledger)
(`FM-REQ39`..`FM-REQ44`, `FM-REQ50`),
[Manager-Agent.md → Manager Conversations](../Manager-Agent.md#manager-conversations)
(`FM-REQ45`..`FM-REQ49`) and the home tree's active branches
([WebUI-PRD.md → WHOME-REQ2](../WebUI-PRD.md#whome-req2-the-left-sidebar-is-a-tree-conversations-then-active-branches)).
The `ah agent areq` and `ah agent conversation`
commands ([CLI/manager.md](../CLI/manager.md)) print the same shapes with
`--json`. Field names are camelCase, timestamps RFC 3339 UTC, errors
Problem+JSON.

##### requirement Ledger

The ledger is computed (level-triggered) from the spec files of every workspace
repository on its agentic mainline and the active branches (proposed cards
included; there is no separate record store), milestones files, the Manager
Journal's `ah agent areq track` entries and release tags. The server recomputes it on
start, every `areq-ledger.refresh-interval` (5 min) and after every write
through this API. Clients poll (suggested 15 s) and compare `revision`.

###### Stage values

`proposed`, `approved`, `planned`, `implemented`, `reviewed`,
`merged_into_agents`, `landed_on_mainline`, `shipped` (the path, in this order),
and the terminal `rejected`, `superseded`, `withdrawn`.
"Undelivered" = every stage from `approved` up to but excluding `shipped`.

###### The requirement key

Every entry has a `key`, used in URLs (URL-encode it; it contains `:`):

- a requirement on its repository's agentic mainline: `<repo>:<ID>`, e.g.
  `agent-harbor:FM-REQ39`;
- a requirement only on an active branch: `<repo>:<ID>@<branch>`.

Every requirement, proposed or not, is a card in a spec file, so every entry has an id.
(Until 2026-11-19 a proposal without a spec file had a `proposal:<slug>` key; the
server answers such a key with `404`.)

###### `AreqEntry`

```text
{
  "key": "agent-harbor:FM-REQ39",
  "id": "FM-REQ39",
  "namespace": "FM",
  "repo": "agent-harbor",
  "specPath": "specs/Manager-Agent.md",  // governing spec file
  "title": "Every operator requirement can be found and followed to delivery",
  "text": "From the moment a Manager proposes a requirement ...",  // card body, Markdown, no heading line
  "stage": "approved",
  "stageSince": "2026-11-18T01:12:00Z",   // null when unknown
  "stuck": false,
  "supersededBy": null,                  // "FM-REQ50" when stage = superseded
  "global": true,                        // shown in every session's changes sidebar
  "branches": ["agents"],                // the agentic mainline and active branches whose spec files hold the card
  "milestones": [
    { "file": "milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org",
      "id": "FM15", "title": "The Requirements Ledger", "status": "planned" }
  ],
  "sessions": ["ux-ledger"],             // computed from the milestones, plus `areq track` journal entries
  "activeBranch": "manager-ux",          // its milestones files' landing target, or the branch it was proposed on; null on the mainline
  "conversationId": "conv_01JD...",      // from the card's Origin: line, or null
  "origin": "the operator's words ...",  // the card's Origin: text, or null
  "provenance": "developer",             // "developer" (operator-stated) | "agent" (agent-added) | null while proposed
  "approvedBy": { "person": "zahary", "role": "founder" },  // or { "policy": "judgement" }; null while proposed
  "overrides": [],                       // [{ "by": {person, role}, "over": {person, role}, "at": "...", "message": "..." }]
  "proposedBy": "manager",               // proposed cards, else null
  "proposedAt": "2026-11-18T01:10:00Z",  // proposed cards, else null
  "approval": null,                      // see below
  "rejection": null                      // { "reason": "...", "at": "..." } when rejected
}
```

`approval`, once the operator approved:

```text
{
  "at": "2026-11-18T09:00:00Z",
  "landing": {
    "state": "pending" | "queued" | "landed" | "pr_open" | "merged" | "failed",
    "repo": "agent-harbor",
    "branch": "areq/approve-fm-areq50",  // the branch carrying the spec edit
    "via": "land_queue" | "pull_request",
    "url": null,                         // the PR, for pull_request
    "message": null                      // why, for failed
  }
}
```

The requirement shows `stage: "approved"` as soon as the approval is recorded. The server
then prepares the spec edit at once: one commit that flips the card in place from
`[status:proposed]` to `[status:approved] [origin:developer] [approved-by:<person>/<role>]`
(with the edited text, if any), on a branch `areq/approve-<id>` on top of the branch
that holds the card, built without touching any checkout (`landing.state: "pending"`, `branch` set, `message` says how it
lands). `ah agent areq land <KEY> --session <handle>`, run in the repo's dev shell,
registers it with the landing queue and pushes it (`queued`), or, when the repository has
no landing queue serving the branch that holds the card, pushes it and opens a PR into that branch (`pr_open`, `url`). Once the card is on the integration
branch the ledger reports `landed`. A failure at any step is `failed` with its reason;
the approval stands. The server never commits to a mainline.

###### `GET /api/v1/areqs`

Query (all optional, combinable):

- `stage=<stage>` repeatable, or comma-separated;
- `repo=<repo>`; `conversation=<conversationId>`;
- `undelivered=true` (approved..reviewed..landed_on_mainline, not shipped/terminal);
- `approvedByPolicy=true` (agent-added requirements awaiting post-hoc review, FM-REQ50);
- `branch=<branch>`;
- `stuck=true`;
- `global=true` (only what the sidebar shows from every session);
- `q=<text>` substring over id, title and text.
- `refresh=true` recomputes before answering (the CLI uses it after a write; the
  UI should not: it would recompute on every poll).

`200`:

```text
{
  "revision": "b3a1c9...",              // changes whenever any entry changes
  "computedAt": "2026-11-18T09:00:03Z",
  "complete": true,                     // false when a repo could not be read
  "errors": [ { "repo": "infra", "message": "git ls-tree failed: ..." } ],
  "counts": { "proposed": 3, "approved": 12, "planned": 40, ... , "undelivered": 61, "stuck": 2 },
  "items": [ AreqEntry, ... ]           // proposed first (newest first), then by repo, id
}
```

`counts` are over the whole ledger, not the filtered `items`.

###### `GET /api/v1/areqs/{key}` → `200 AreqEntry`, `404`

###### `PATCH /api/v1/areqs/{key}` (reword)

Body: `{ "title"?: string, "text"?: string }` (at least one).
`200 AreqEntry`. Allowed while `stage = proposed`; `409 Conflict` for any other
stage (its `detail` names the stage), except that an agent-added requirement
(`provenance: "agent"`) may be edited too. The edited text is a spec edit of the
card and lands the way approval's does, through the landing queue or a pull
request into the branch that holds it
([Manager-Agent.md → Approving, rewording and rejecting](../Manager-Agent.md#approving-rewording-and-rejecting)).
☐ TODO (ux-ledger): the in-place card edit replaces the proposal-record path,
which the operator struck on 2026-11-19.

☐ UI actions (2026-11-25, [UI-Actions-On-Session-Files.md](../UI-Actions-On-Session-Files.md)
UIA-REQ12): approve, reject and reword take `expect: { stage, title, text }` (the
card as the operator read it) and an `Idempotency-Key`. When a live session's
workspace holds the card, the edit is applied there by the session's executor
(the answer adds `appliedIn: { sessionId, path, version }` and
`approval.landing.via: "session"`), and refusals are those of
`POST /api/v1/sessions/{id}/file-actions`: `409 base_mismatch` with
`current.areq` (the `AreqEntry` now), `503 executor_unreachable` (nothing is
recorded or queued, and the landing path is not used in its place),
`504 executor_no_answer`. With no live session holding it, the landing path
below stands. The approval is recorded once the edit is applied or prepared.

###### `POST /api/v1/areqs/{key}/approve`

Body (optional): `{ "title"?: string, "text"?: string }`: approve as reworded,
in one click. `200 AreqEntry` with `stage: "approved"` and `approval.landing`.
`409 Conflict` when it is not proposed, or when the workspace could not be read
completely (no number can be assigned safely; `detail` names what failed). The Manager may not call it
(`403`): approval is the operator's.

**Who may decide, and the session listener** (agent-upgrades P3, 2026-11-18;
☐ sign-off by the SDS5 owner pending, `specs/Sensitive-Data-Sources.md` § Daemon
authentication as implemented). Approve, reject and reword are the operator's: they
need an organization `owner` or `operator`, and a request carrying an agent session's
credential (`AhSessionToken` or `AhSdkToken`) is refused with `403` whatever role the
deployment grants. The conversation routes and the requirement and active-branch reads
are allowlisted on the daemon's token-only session listener for a live session's
capability token, so a sandboxed Manager can use them. A conversation turn's author,
and whether a caller may start or post as the Manager, derive from that token (its
session), never from the request body: a request without an
agent credential is the operator's and may not claim `author: manager` or a non-operator
`origin` (`403`), and a session that is not the Manager's is refused (`403`).

A session is the Manager's when its execution contract's launch caller kind is
`manager`, which only the server's own Manager launch writes; the
`ah.manager.role` label is not the marker, because any task launch can carry a
label. The route layer makes this check on every one of these routes, so a
session that is not the Manager's (a worker carrying the label, or one with no
contract) is refused on all of them, on a single-user daemon too. On a
multi-tenant hub the same routes admit the Manager's session token, acting for
the session's own organization and team with no user and no organization role;
the four ledger reads (`GET /areqs`, `/areqs/{key}`, `/active-branches`,
`/initiatives`) are refused (`403`) to a session token there, because the requirement
ledger is one hub-wide ledger that is not tenant-scoped until FM25. (Recorded
2026-11-26, option 1 of the Manager-marker issue; approved 2026-11-26 by
operator, relayed by fm-mgr.)

<a id="a-managers-credential-and-the-consent-rule"></a>

**A Manager's credential and the consent rule** (FM23, B38, decided
2026-11-26; approved 2026-11-26 by operator, relayed by fm-mgr). The credential a
Manager session gets for the ordinary CLI is an owner Bearer JWT: `sub` is the
installer, `org_id` the Manager's organization, and one more claim,
`ah_manager_session`, names the Manager session. The server sets that claim when
it mints the token (executors do not hold the signing key) and it is inside the
signed token, so a client cannot add or alter it; a token without it is the
installer's own, and every other reader ignores it. Where a request's validated
token carries the claim, the server applies the
[consent rule](../Manager-Agent.md#the-consent-rule) to the session the
request acts on, on `POST /api/v1/sessions/{id}/prompt`, `POST
/api/v1/sessions/{id}/input`, `POST /api/v1/sessions/{id}/feedback/{request}/respond`,
`POST /api/v1/tasks/{id}/feedback/{fid}/respond` and `POST
/api/v1/sessions/{id}/permissions/{reqId}`, `POST
/api/v1/sessions/{id}/sudo-approvals/{rid}/decision` and `POST
/api/v1/sessions/{id}/domain-approvals/{rid}/decision` (`ah inbox answer` uses the session feedback respond route,
or the task's for a request that names no session (☐ not implemented), and `ah inbox approve` the session's with `confirm`: a request that is a held permission gate needs
`permissions`, a question `questions`):

- the claimed session must be a Manager session (its execution contract's launch
  caller kind is `manager`) of the caller's organization, else `403` (a worker, a
  missing session and another organization's Manager are all refused);
- the target session is in the caller's organization (`404` otherwise, as for any
  caller), and the mandate in force for it, as this server reads it for the
  session's workspace
  ([Manager-Agent.md → FM-REQ8](../Manager-Agent.md#fm-req8-drafted-and-automatic-answers-on-a-timeline)),
  must cover the act, with the categories read as the Manager's own consent
  boundary reads them: answering a question needs `questions` (or `all`), deciding a
  permission needs `permissions` (or `all`), and prompting the session needs
  `continue` (or any category that implies it). Under a mandate whose set is empty or `none`,
  or one that cannot be read, no Manager act is admitted, a bare `continue` included. Under a set
  of `continue` alone, only `continue` is: a prompt that urges the session on and decides nothing
  ([Agent-Question-Automation.md § Category values](../Agent-Question-Automation.md#category-values)).
  Who the session's operator is, how it was launched, and which session's event
  started the Manager's fork do not enter the check. The refusal is `403`
  with `{"code": "manager_mandate_not_covered"}`, or
  `{"code": "manager_mandate_unreadable"}` while the mandate cannot be read
  (approval: pending: the mandate, and the refusal's codes).

The token is owner-scoped in its tenant, but a request authenticated by a token that
carries the claim is **deny by default** (proposed by the driver and told to fm-mgr,
approval pending: B38 is "A now, C later", and this is the interim, Manager-only
application of C, keyed on the signed claim). The tenant middleware, with the claim and
before any handler, allows it only on an explicit allowlist and answers `403` with
`a Manager token may not call this route` on every other route, so a route added to the
router is refused until it is listed. The allowlist
(`manager_consent::MANAGER_TOKEN_ALLOWLIST`, each entry documented in the code):

- reads (`GET`, and `HEAD`): `GET /sessions`, `/sessions/resolve`, `/sessions/{id}`,
  `/sessions/{id}/info`, `/sessions/{id}/events` and `/events/history`, the pending
  `/sessions/{id}/sudo-approvals` and `/domain-approvals`, `GET /tasks`, `/tasks/{id}`,
  `/tasks/{id}/sessions`, `/tasks/{id}/events`, `/tasks/{id}/feedback` and
  `/tasks/{id}/feedback/{fid}`, `GET /inbox` and `/inbox/events`, `GET /executors`,
  `/executors/summary`, `/executors/fleet-availability`, `GET /agents`. The event
  streams are allowed because they only read;
- creation as the ordinary CLI does it: `POST /tasks` and `POST /sessions`;
- the Manager's own conversation routes (`/manager/conversations` and its `{id}`,
  `turns`, `settle` and `reopen`), and the four requirement ledger reads, which a multi-tenant hub
  still refuses (`403`) as for a session token until FM25;
- the seven acts above that the consent rule guards (enforced by `enforce_manager_consent` after this
  gate);
- briefing: `POST /sessions/{id}/messages` (`ah agent command message`), to any session of
  the Manager's tenant with **no** consent check (approved 2026-11-28 by operator, relayed by
  fm-mgr): a briefing is a message the receiving session may ignore (B33), unlike a prompt,
  which it acts on and which stays consent-guarded. The handler's own tenant check still
  answers `404` for another tenant's session.
- the Manager session's own claim: `POST` and `DELETE /inbox/items/{itemId}/claim`, under
  the Manager session's id and only on an item whose act the mandate covers
  (_Approved 2026-12-06 by ZK (Manager session's own claim)._;
  [Claim an inbox item → A Manager session's own claim](#a-manager-sessions-own-claim)).
- _Approved 2026-12-18 by ZK (manager ask and the Secretary)._ The Manager's bundle,
  `PUT /inbox/items/{itemId}/enhancement`, with no consent check (§ Attach the Manager's
  bundle to an item).

A JSON answer to a Manager token has every `apiKey` and `api_key` field replaced with
`[redacted]` (an LLM provider key a launch carried is otherwise returned by the session
reads); an answer that is not JSON (an event stream) is passed as it is.

Not allowed, among everything else: the `/terminal` and
`/pty` WebSockets (they type into a session), suggestion approval, stop, pause, resume,
delete, branch, switch-os, model, continuations, shares and participants,
`/approval-requests/{id}/decision`, `/areqs/{key}/approve` and `/reject`, conversation
dispatch and proposal decisions, a Manager decision's delivery, endpoint-approval decisions, and every read
that returns a secret or a credential (credentials, vault, LLM proxy tokens, enrollment
and bootstrap tokens) or a session's content (files, diffs, logs, recording, LLM traffic,
shares). `ah inbox answer` and `ah inbox approve` (FM-REQ54, approved 2026-11-26) add no route: both use
`POST /sessions/{id}/feedback/{request}/respond`, which is on the allowlist with its consent check
(`permissions` when the request is a held permission gate, else `questions`). For a request that names no
session (☐ not implemented; _approved 2026-12-27 by the principles council (q-20261225T024409-627735)_), `ah inbox answer` uses `POST /tasks/{id}/feedback/{fid}/respond`, which is on the allowlist too and
needs `feedback` in the default auto-answer set of the task's creator (as built; the text on Manager mandates, whose approval is pending, replaces this with the mandate of the task's workspace). An approval request's decision routes stay
refused to a Manager token (the operator decides them). A token without the claim (the installer's own, an
API key, a session capability token, the WebUI) is unchanged. General scoped JWTs, for any
credential, stay the later issue
(`issues/2026-11-26-scoped-jwts-an-optional-scope-claim-enforced-deny-by-default.org`).
What keeps other processes on the machine from reading the token is the sandbox profile
the Manager session is configured with (B39: the Manager follows the configured sandbox
profile like any session).

A Manager session receives the token in its environment (FM23 step 2): `AH_JWT` holds it and
`AH_API_BASE_URL` the server's origin (the CLI appends `/api/v1`). Its lifetime (FM23 step 5,
approved 2026-11-29 by operator, relayed by fm-mgr) depends on where the session runs: for a session
placed on an executor it expires at the placement's hard deadline (the placement time plus the
deployment's maximum session lifetime); for a session the server launches on its own executor it lives
as long as the session's capability token (30 days by default) from the launch. Each launch, relaunch, dispatch or resume of the session mints a new one (no live
refresh: the running process's environment is fixed). Its `sub`, the installer, is stored with the
session (`manager_session_installers`), so a restarted server still mints it. A resumed Manager
session receives the pair in its `ResumeAgent` the way a dispatch does (sealed behind the command's
credential reference), only from an executor whose `sessions.resume` is 1.1.0 or later. The token is never part of a session's
stored launch record, an event, an API answer or a log line. A Manager session placed on an
organization's executor (FM23 step 4b, approved 2026-11-28 by operator, relayed by fm-mgr) gets
the same two variables from the hub, minted at each dispatch and carried in the `ExecuteAgent`
request's `credential_env`: the placement's stored request never holds them, and the durable command
carries only its single-use credential reference (the token sealed in the command's credential grant
until the executor redeems it). There `AH_API_BASE_URL` is the deployment's canonical origin
(`platform.canonical_origin`), the origin executors reach the hub by (approved 2026-11-29 by operator, relayed by fm-mgr). On a real-hosted server the platform
router (`/api/v1/user/me`, orgs, billing, vault, ...), which is merged outside the tenant
middleware, answers `403` `a Manager token may not call the platform routes` to a token that
carries the claim.

###### `POST /api/v1/areqs/{key}/reject`

Body (optional): `{ "reason"?: string }`. `200 AreqEntry` with
`stage: "rejected"`. `409` when not proposed.

##### Manager Conversations

###### `ConversationSummary`

```text
{
  "id": "conv_01JD2X...",
  "title": "requirement ledger in the TUI",
  "origin": "operator" | "event" | "schedule" | "split" | "agent",
  "originReason": null,                 // free text from the Manager for event/schedule
  "agent": "manager",                   // the journal-mode agent whose conversation this is: "manager" or a voice app's id
  "askedBy": null,                      // origin = agent: { "sessionId"?, "label"? }, the asking session or a relayed label
  "mandate": "answer",                  // "answer" | "enhance", fixed at creation
  "originEvent": null,                  // { kind, title, url?, at? } of an event origin (HOME-22)
  "splitFrom": null,                    // conversation id when origin = split
  "state": "active" | "settled" | "hidden",
  "createdAt": "...",
  "lastActivityAt": "...",
  "settledAt": null,
  "settleNote": null,
  "hidesAt": null,                      // settledAt + hide delay, when settled
  "unread": true,                       // a Manager/system turn after the operator's last read
  "turnCount": 4,
  "lastTurn": { "seq": 4, "author": "manager", "preview": "First 200 chars...", "at": "..." },
  "waiting": { "proposedAreqs": 2, "feedbackRequests": 0 },  // badge; feedbackRequests is 0 until forks link to the inbox
  "summary": null,                      // written on expiry (FM-REQ48), Markdown
  "currentSessionId": "s_01JD...",      // the session that answered the latest Manager turn, which takes the next message within conversation-stickiness-secs; null before one
  "sessionId": "s_conv_01JD...",        // the conversation's own session id, whose event stream is the fused stream
  "main": false,                        // the Manager's main conversation (one per Manager; never settled or hidden; listed first)
}
```

_Approved 2026-12-17 by ZK (manager ask and the Secretary)._ `origin: "agent"` and
`askedBy`; _approved 2026-12-18 by ZK (manager ask and the Secretary)_: `agent` and `mandate`
([Manager-Agent.md → Questions from the command line](../Manager-Agent.md#questions-from-the-command-line-ah-manager-ask)).
`agent` names the agent operated in journal mode that the conversation belongs to: the
routes below serve the conversations of every such agent, and the Manager's are those
with `"agent": "manager"`. An `agent` conversation is the asking agent's
(_Approved 2026-12-17 by ZK (mgr-ask ruling 1: an agent's thread is the asking agent's conversation)._):
it is never announced in the main conversation and makes no inbox item for being started.
Its Manager turns wait on the asker, so their ending makes none either.

###### `Turn`

```text
{
  "seq": 3,                              // 1-based, dense per conversation
  "author": "operator" | "manager" | "system" | "agent",
  "text": "Markdown",
  "at": "...",
  "forkSessionId": null,                 // the event fork that served a manager turn
  "bundle": null                         // a manager turn of an enhance conversation: its DecisionBundle
}
```

_Approved 2026-12-17 by ZK (manager ask and the Secretary)._ `author: "agent"` is the
asker's turn in an `agent` conversation. It starts no distillation session (FM-REQ28
reads the operator's turns only). _Approved 2026-12-18 by ZK (manager ask and the Secretary)._ `bundle`, a `DecisionBundle`
([Manager-Agent.md → The decision bundle](../Manager-Agent.md#the-decision-bundle)):

```text
{
  "verdict": "ready" | "refine",
  "links": [ { "target": "specs/Inbox-Prioritization.md#next-item-selector", "label": "Next-item selector", "why": "owns the order" } ],
  "situation": "a few lines, soft limit manager.situation-limit (default 1200 characters): who and what the decision affects, what each option does",
  "gaps": [ "string" ],
  "requests": [ "string" ]               // verdict = refine: what the asker must add or change
}
```

A bundle with any other field is `400`. The `situation` limit is soft
(_Approved 2026-12-17 by ZK (manager ask and the Secretary)._): a `situation` longer than
`manager.situation-limit` (default 1200 characters; a workspace configuration value,
[Configuration.md → `[manager]` Section](../Configuration.md#manager-section)) is
stored whole, and the answer that accepted it (`201 Turn`, or the `200` of
`PUT /inbox/items/{itemId}/enhancement`) carries
`"warnings": [{"code": "situation_over_limit", "limit": 1200, "length": 1534}]`. An
answer with no warning has no `warnings` field.

###### `GET /api/v1/manager/conversations`

Query: `state=active|settled|hidden|all` (default: what the tree shows =
active + settled that are not yet hidden). _Approved 2026-12-18 by ZK (manager ask and the Secretary)._
`agent=<name>` lists that journal-mode agent's conversations (default `manager`),
`origin=agent` lists `agent` conversations, which are left out otherwise, and `askedBy=<sessionId>` lists the conversations that
session asked. `200`:

```text
{
  "items": [ ConversationSummary, ... ], // active (newest activity first), then settled (newest settle first)
  "hideSettledAfterSecs": 259200
}
```

###### `POST /api/v1/manager/conversations`

Body: `{ "message": string, "title"?: string, "origin"?: "operator"|"event"|"schedule"|"split",
"splitFrom"?: string, "originReason"?: string }`. From the WebUI, `origin` is
omitted (operator), and `title` defaults to the message's first line (≤ 80
chars). The Manager (`ah agent conversation start`) sends `origin` and its
first message becomes a `manager` turn. `201` `Conversation` (=
`ConversationSummary` + `"turns": [Turn]`). `400` when `origin = split` without
`splitFrom`, or `splitFrom` unknown.

_Approved 2026-12-17 by ZK (manager ask and the Secretary)_ (`ah manager ask`,
FM-REQ57), except the points marked ☐ pending. The body also takes
`"agent"?: string`, `"mandate"?: "answer"|"enhance"` (default `answer`; the value `enhance`: _Approved 2026-12-18 by ZK (manager ask and the Secretary)._) and
`"asker"?: string` (_approved 2026-12-18 by ZK (manager ask and the Secretary)_).

- **Which agent** (_Approved 2026-12-18 by ZK (manager ask and the Secretary)._). `agent` (default `manager`) names the journal-mode agent
  the conversation belongs to: `manager`, or a journal-mode voice app's `[[voice_apps]]`
  `id`. The ACP facade offers each of these agents as its own agent
  ([ACP.md → The Manager's conversations as ACP sessions](../ACP.md#the-managers-conversations-as-acp-sessions)).
  `404 {"code": "unknown_agent"}` when the server operates no agent by that name,
  `400 {"code": "not_journal_mode"}` for an agent operated in `session` mode, and `400`
  for `mandate: "enhance"` with an agent other than the Manager. Every later route
  takes the conversation id alone.
- **A session asks.** A session capability token (`AhSessionToken`) may create a
  conversation. The server sets `origin: "agent"` and `askedBy.sessionId` to the
  token's session, whatever the body says, and the message is an `agent` turn. With
  that token the session may read the conversations it asked (`GET` the conversation,
  `turns` and `events`) and add `agent` turns to them; every other conversation is
  `404` to it, and the other conversation routes are `403`.
- **A user relays an agent's question** (_Approved 2026-12-18 by ZK (manager ask and the Secretary)._). With a user credential, `asker` sets
  `origin: "agent"` and `askedBy.label`, and the message is an `agent` turn.
  `asker` with a session token is `400`.
- _Approved 2026-12-18 by ZK (manager ask and the Secretary)._ A Manager's token may not create an `agent` conversation (`403`,
  `asker` or not).
- **Forwarded to the hub.** _Approved 2026-12-18 by ZK (manager ask and the Secretary)._
  The hub's Manager answers the questions of the sessions on every executor of the hub,
  a hub it cannot reach is `502` (`hub_unreachable`, CLI exit 5), and a session the hub
  does not know, or a server connected to no hub, is answered by that server's own
  Manager
  ([Manager-Agent.md → Questions from the command line](../Manager-Agent.md#questions-from-the-command-line-ah-manager-ask),
  "Which Manager"). ☐ Pending (how the call crosses): a daemon forwards the conversation
  calls a session token makes on its session listener (this route, `GET` the
  conversation, `turns` and `events`), for a session the hub placed or that is
  registered with the hub, to the same route on the hub over its fleet connection, as a
  server-to-server call with the fleet-connection credential, the way the scheduler's
  decisions and a relayed prompt travel (§ Claim an inbox item), and streams the hub's
  answer back. The forwarded call names the asking session; the hub sets
  `askedBy.sessionId` from that name only for a session on the forwarding executor and
  refuses any other with `403`. The conversation lives on the hub under the hub's id. A
  user's create is not forwarded: the user names a hub with `ah manager ask --hub`.

###### `GET /api/v1/manager/conversations/{id}` → `200 Conversation` (all turns), `404`

###### `originEvent` (2026-11-24)

Operator requirement (2026-11-24), verbatim: "You should build the gaps that were
identified." The home page's event-started conversation opens with a row naming the event
and linking to its source ([home.md](../Design-System/WebUI/home.md) HOME-22), which
`originReason` (free text) cannot carry. `originEvent` is
`{ "kind": string, "title": string, "url"?: string|null, "at"?: RFC3339|null }`: the
event's kind as the Manager names it (`release-gate`, `ci`, `issue`, `schedule`), one line
naming it ("Release gate failed on macOS · 0.6.17"), the page of its source, and when it
happened. The Manager sends it on `POST /api/v1/manager/conversations` with
`origin: "event"`; it is `null` for other origins and absent from older servers, where the
WebUI shows `originReason` instead (built: `webui/app/src/pages/home/HomePageView.tsx`
`OriginEventRow`). Built on the server (`ux-gaps`): `ConversationOriginEvent` in
`ah-rest-api-contract` `areq_ledger.rs`, kept by the conversation store; a `POST` with
`originEvent` for another origin, or without `kind` or `title`, is `400`. ☐ `ah agent
conversation start` does not send it yet.

###### `GET /api/v1/manager/conversations/{id}/feedback?status=pending` (2026-11-24)

Operator requirement (2026-11-24), verbatim: "You should build the gaps that were
identified." The open questions of a conversation, for the question strip at the top of the
Manager conversation's centre column ([feedback.md](../Design-System/WebUI/feedback.md)
FB-8, HOME-21). `200 FeedbackListResponse` (the task-scoped list's shape): the feedback
requests whose `sessionId` is one of the conversation's forks (every turn's
`forkSessionId` and `currentSessionId`), oldest first, filtered by `status` like the
task-scoped list. Each item keeps its own `taskId`, and an answer goes to the task-scoped
`POST /api/v1/tasks/{taskId}/feedback/{fid}/respond`, whose `200 { accepted: false, … }`
the WebUI shows as a failure (AQA-REQ2/3). `waiting.feedbackRequests` counts the same set.
`404` for an unknown conversation. A server without the route answers `404`/`405`/`501` on
it; the WebUI then shows, where the strip would be, that the conversation's questions
cannot be listed here and to answer from the inbox (built:
`webui/app/src/pages/home/rest-api.ts` `listConversationQuestions`,
`home-gaps.test.tsx`). Built on the server (`ux-gaps`):
`handlers::manager_conversations::list_conversation_feedback` over the forks named by the
turns' `forkSessionId` (`currentSessionId` is not filled yet); `GET
/manager/conversations/{id}` fills `waiting.feedbackRequests` the same way (the list route
still reports 0). An unknown `status` is `400`.

###### `GET /api/v1/manager/conversations/{id}/turns?last=<N>&since=<RFC3339>&afterSeq=<n>`

`200 { "items": [Turn, ...] }`, oldest first. `afterSeq` is for polling a
live conversation.

###### `GET /api/v1/manager/conversations/{id}/events` (SSE)

_Approved 2026-12-11 by ZK (FM27 Manager conversations)._ The conversation's fused stream
([Manager-Agent.md → A conversation is a session](../Manager-Agent.md#a-conversation-is-a-session)).
It replays from the start, or from after `Last-Event-ID` or `from`, and then
follows the conversation live. It has three frame types:

- `turn`: a `Turn`. An operator turn is the session's user message. A Manager
  turn marks that reply as final; its text is the last message the serving
  session already streamed.
- `lineage`: `{ "sessionId", "role": "reply" | "distill", "forTurn": <seq>,
"reused": bool }`, one per routing decision, in the order the decisions were
  made. A session's first lineage frame comes before its first event. `reused`
  is true when the turn router kept the conversation's live session
  (stickiness), and false for a fresh fork.
- `session`: `{ "sessionId", "event": SessionEvent }`. An event of a serving
  session, in the shape `GET /sessions/{id}/events` sends it. The prompts the
  server gave that session (its seed and its kick-off) are left out.

A frame's id resumes the stream after it: a reconnect gets every frame not yet
delivered, and none twice. The same stream is served at
`GET /api/v1/sessions/{sessionId}/events` for the conversation's `sessionId`.
`404` for another tenant's conversation.

###### `POST /api/v1/manager/conversations/{id}/turns`

Body: `{ "text": string, "author"?: "operator"|"manager", "forkSessionId"?: string }`.
The WebUI sends only `text` (an operator turn). _Approved 2026-12-17 by ZK (manager ask
and the Secretary)._ In an `agent` conversation a turn without `author: "manager"` is an
`agent` turn, and a session token adds only `agent` turns to the conversations it asked
(`403` for `author: "manager"`). _Approved 2026-12-18 by ZK (manager ask and the Secretary)._
`"bundle"?: DecisionBundle` comes with a `manager` turn of an `enhance` conversation,
which requires it (`400` without it, and `400` for a bundle elsewhere). The Manager's
`ah agent conversation` sends `author: "manager"` and its fork's session id. `201 Turn`. A turn in a settled or hidden conversation
makes it `active` again (FM-REQ46). The turn router decides where an
operator turn goes
([Manager-Agent.md → The turn router](../Manager-Agent.md#the-turn-router);
FM-REQ27, FM-REQ47). Within `conversation-stickiness-secs` it goes to the
conversation's own session, while the journal items recorded since that session's seed stay
under `conversation-stickiness-journal-tokens`. _Approved 2026-12-20 by ZK (FM27 journal volume and distillation verdict; q-20261220T225628-ed621d)._ Once the conversation has gone quiet, it goes to a
fresh fork from the latest journal, whose kick-off prompt names the conversation
and its history (the template is
`ah-lib/agents/manager/Conversation-Kickoff.md`). When the server runs no
Manager, or the fork fails, a `system` turn says so. The answer arrives as a
later turn and streams on the conversation's events.

###### `POST /api/v1/manager/conversations/{id}/settle`

Body: `{ "note"?: string }`. `200 ConversationSummary`. `409 Conflict` for the
main conversation, and while a
proposed requirement belongs to it; its `detail` names their keys (FM-REQ46). An open feedback request of the
conversation refuses it too (FM-REQ46). ☐ Later (ux-ledger): the conversation's
forks are not linked to the inbox yet, so v1 checks proposed requirements only.

###### `POST /api/v1/manager/conversations/{id}/reopen` → `200 ConversationSummary`

###### `POST /api/v1/manager/conversations/{id}/read`

Body: `{ "seq"?: number }` (default: the last turn). Marks turns read for the
`unread` flag. `204`.

###### `PATCH /api/v1/manager/conversations/{id}`

Body: `{ "title": string }`. `200 ConversationSummary`.

##### Active branches

An **active branch** ([Glossary](../Glossary.md), operator, 2026-11-19, replacing
the initiative) groups the `.milestones.org` plans whose `* Document` declares it
with `:landing_branch:`; a plan without one belongs to its repository's agentic
mainline. A **campaign** is one such plan, read at its branch. State is computed
from the milestones (most plans keep no document `:status:`).

###### `GET /api/v1/active-branches?state=active|all`

`GET /api/v1/initiatives` is a deprecated alias with the same answer, kept until
the WebUI moves to the new path. Default `active`: branches with a running or
planned campaign or a live session. `200`:

```text
{
  "computedAt": "...",
  "items": [
    {
      "id": "branch:manager-ux",                // the branch name
      "title": "manager-ux",                    // the branch, with its repository when two repositories differ
      "state": "planned" | "running" | "completed",   // running first, then planned, then completed
      "undeliveredAreqs": 4,                    // undelivered requirements whose activeBranch is this branch
      "campaigns": [
        {
          "id": "agent-harbor:milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org",
          "title": "Fleet and Campaign Manager Architecture, ...",
          "repo": "agent-harbor",
          "planPath": "milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org",
          "branch": "agents",
          "state": "running",
          "milestonesCompleted": 7,
          "milestonesTotal": 19,
          "deliverablesCompleted": 61,          // ticked and all deliverable checkboxes of the
          "deliverablesTotal": 118,             //   plan; absent for a plan with none
          "currentMilestone": "FM1",            // :current_milestone:, else the first not completed
          "manager": "@fm-mgr",                 // the plan's :manager:, or null
          "sessionIds": []                      // sessions working on its milestones
        }
      ]
    }
  ]
}
```

`deliverablesCompleted` and `deliverablesTotal` (operator, 2026-11-24: "We can
count the deliverables for the circles") count the checkboxes of the plan's
milestones' `*** Deliverables` sections: `- [x]` (or `- [X]`) is done, `- [ ]`
and `- [-]` are not, and boxes elsewhere in a milestone do not count. The
sidebar's pies count them
([WebUI-PRD.md → WHOME-REQ8](../WebUI-PRD.md#whome-req8-a-sidebar-row-is-a-pie-a-title-and-a-sub-session-count)).
Both are absent for a plan with no deliverable checkbox, and from older
servers; the WebUI then counts its milestones. Built (`ah-areq-ledger`
`milestones.rs`, `active_branches.rs`).

Sessions under a campaign beyond `sessionIds` come from `GET /api/v1/sessions` as
ux-home planned; every live session goes under its branch (no "Other sessions" group).

##### Changes (owned by ux-changes)

`GET /api/v1/manager/changes` and `GET /api/v1/sessions/{id}/changes`, the changes
sidebar's data in the Manager-conversation and branch-session scopes, are owned by
ux-changes and built on the review record (`crates/ah-rest-server/src/review_record.rs`).
Their shapes are specified with the sidebar
([Task-Details-Review-Sidebar.md → RS-REQ10](../Task-Details-Review-Sidebar.md#rs-req10-the-scope-follows-the-page-branches-for-the-manager-milestones-or-commits-for-a-branch)),
not here. Their Requirements category (the requirements) reads this ledger (`GET /api/v1/areqs`).

#### TaskOrchestrationSDK

Manager agents use raw HTTP with `Authorization: AhSdkToken <token>` or the
thin TypeScript/Python wrappers described in
[Task-Orchestration-SDK.md](../Task-Orchestration-SDK.md). SDK tokens are
task-scoped: any endpoint outside this allowlist returns `403`, as does any SDK
endpoint addressed to another task or another task's session.

SDK tokens carry the task and its organization as signed claims, and a
multi-tenant deployment resolves an `AhSdkToken` request in that organization.
Every replica of a deployment signs them with the deployment's
`AH_SDK_TOKEN_HMAC_KEY`, so any replica verifies any replica's token
([Task-Orchestration-SDK.md](../Task-Orchestration-SDK.md)).

- `GET /api/v1/sdk` - discover SDK version, task id, and capabilities.
- `POST /api/v1/tasks/{id}/sub-sessions` - spawn a task-scoped sub-session
  using infrastructure choices inherited from the task. In a hosted deployment
  the sub-session is placed on the task's fleet:
  the organization's live executors serving the task's team that satisfy the
  task's and the sub-session's `requires`, preferring the executor the task
  already runs on. Nothing qualifying is `409 no_matching_executor`, before any
  session exists. A fleet with nothing connected reports `executor.connected`
  in `unmet`. The sub-session's outcome never finalizes its task; the task is
  final once all of its sessions are. A hosted task's graph (and so
  graph-node admission), loop state, memory, milestone append and context
  files are task state in the task's workspace on its executor, and are read
  and written there; a graph node is placed exactly like a sub-session. When
  that executor is not connected they answer
  `503 {"code": "executor_unavailable"}`, never the server's own disk
  ([Hosted-Tenant-Isolation.md §The server's own filesystem](../Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).
  A sub-session whose ancestry includes a session prepared from a named
  starting point (the task was launched with
  `executionProfile.namedStartingPoint`, or a session it names in
  `parentSessionIds` or `continuesFrom`, or one the server records any of
  them as spawned by, forked from or continuing, was) is refused with `422`
  and the diagnostic `named-starting-point-sub-sessions-unsupported` on
  `(lineage)`, as is one whose ancestry the server cannot determine; nothing
  is reserved, recorded or placed
  ([Named Starting Points](../Named-Starting-Points.md#eligibility-at-admission-nsp5),
  "Sub-sessions under a named starting-point session"). The same refusal
  applies to a task-graph node (`PUT /api/v1/tasks/{id}/graph`), which fails
  with the diagnostic in its error, and to a session operation
  (`POST /api/v1/tasks/{id}/operations`, kind `session`, and an operation's
  execution session), which fails with `dispatch_failed` whose detail
  carries the diagnostic. Developer-machine contraction (focus only) records
  no contraction on the server and is unaffected.
- `GET /api/v1/tasks/{id}/loop-state` - read task loop state. The response body
  includes `stateJson` and `etag`, and the HTTP response carries the same ETag.
- `PUT /api/v1/tasks/{id}/loop-state` - write task loop state. Requires
  `If-Match`; stale values return `412 Precondition Failed`.
- `POST /api/v1/tasks/{id}/milestones/append` - append a typed SDK entry to the
  task's `*.milestones.org` file. Files below the workspace are opened without
  following links: a link is not a milestone file for an append. The new
  content replaces the file at once. On Linux and macOS the new file takes the
  old one's read, write and execute permissions; if its group cannot be kept,
  the group gets no more than everybody has. An append that would make the file
  larger than 8 MiB answers `413 Payload Too Large`.
  When no file that was read has the milestone and some file or folder could not
  be read, nothing is written and the answer is an error.
- `GET /api/v1/tasks/{id}/memory/{filename}` - read manager memory.
- `PUT /api/v1/tasks/{id}/memory/{filename}` - atomically replace manager
  memory.
- `POST /api/v1/tasks/{id}/memory/{filename}/append` - append manager memory.
- `POST /api/v1/tasks/{id}/memory/search` - search manager memory files.

Memory filenames must match `^[a-z0-9][a-z0-9-]{0,62}\.md$`. The server
enforces a 1 MiB per-file cap and a 50 MiB per-task memory workspace cap. Loop
state and task graph have a cap of 4 MiB each.

Loop state, task graph and memory files are read and written below the
workspace without following a link, and only as regular files. A link in the
place of such a file, or of a folder it lies in, is an error of the request; a
memory search passes over a linked file. A write replaces the file at once,
with permissions as for a milestone append.

#### Semantic Search

Endpoints for querying a workspace's semantic index (hybrid BM25 + vector search over project documentation stored in `.ah/semantic-index.db`).

- `POST /api/v1/semantic-search` - Query the workspace's semantic index.

  Request:

  ```json
  {
    "workspace_path": "/home/user/my-project",
    "query": "authentication flow",
    "doc_types": ["spec", "milestone"],
    "limit": 5
  }
  ```

  Response `200 OK`:

  ```json
  {
    "results": [
      {
        "document": {
          "id": "specs/Auth-Flow.md",
          "source_path": "specs/Auth-Flow.md",
          "doc_type": "spec",
          "title": "Authentication Flow",
          "last_modified": "2025-09-15T10:30:00Z",
          "tags": ["auth", "security"]
        },
        "score": 0.87,
        "snippet": "The authentication flow begins with...",
        "match_type": "hybrid"
      }
    ],
    "query": "authentication flow",
    "document_count": 42
  }
  ```

  Notes:
  - If the index does not exist at the workspace path, returns empty results (not an error).
  - `doc_types` is optional; valid values: `spec`, `milestone`, `code_doc`, `dependency_doc`, `memory`.
  - `limit` is optional (default: 10).

- `GET /api/v1/semantic-search/status?workspace_path=/home/user/my-project` - Check whether an index exists.

  Response `200 OK` (index exists):

  ```json
  {
    "exists": true,
    "document_count": 42,
    "db_path": "/home/user/my-project/.ah/semantic-index.db"
  }
  ```

  Response `200 OK` (no index):

  ```json
  {
    "exists": false,
    "document_count": null,
    "db_path": "/home/user/my-project/.ah/semantic-index.db"
  }
  ```

#### File Operations and Diffs

> **Status: Implemented through M11 for snapshot-backed session diffs and file browsing, with durable terminal executor capture.** The session-scoped multi-file diff endpoint `GET /api/v1/sessions/{id}/diff` is implemented on AgentHarborFS snapshot anchors for Task Details. M11 adds session file listing, modified-file metadata, ranged raw file content, and per-path diff chunks. The file browsing endpoints read from the session's selected/head snapshot by default, or an explicit `snapshotId` query when supplied; they do not read from an unrelated host workspace. VM/devcontainer sessions whose workspace is executor-resident are pulled while live and are captured into the bounded server-owned bundle specified above before terminal teardown, so these same surfaces and their `ah session` CLI clients remain available after route removal and server restart. Workspace tree browsing endpoints remain planned.

For local Git fallback, an incomplete terminal capture must not be reported as a
successful empty diff. Files and diff requests return HTTP 500 with problem type
`https://docs.example.com/errors/session-inspection-incomplete` when the ending
manifest is not finalized or a repository capture failed. The public detail names
the missing ending snapshot or reports `repository <path>: capture failed at end`;
Git stderr remains in server diagnostics. A live session's capture that has not
finished within the answer deadline (10 s by default) is answered `503` with a
`Retry-After` header and problem type
`https://docs.example.com/errors/inspection-in-progress`, extended with `code:
"inspection_in_progress"` and `retryAfterSeconds`; the capture continues and a
retry is answered from it. A read the hub relays for a daemon (the diff, participants, snapshot list, file list, file metadata and per-file diff) is not held for the answer deadline: while a capture runs, the daemon answers its `503 inspection_in_progress` at once and the hub relays it, so the hub's 5 s relay timeout never ends a read that a running capture would answer later (PLB-REQ7 in `WebUI-Task-Page-Load-Budget.md`). Capture and retention rules, and the answer deadline,
are specified in [Session CLI](../CLI/session.md#ah-session-filesfilediff).

Endpoints for TaskDetails page file browsing and diff viewing:

- `GET /api/v1/sessions/{id}/files` → List all files modified during the session.

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "path": "src/auth.ts",
        "status": "modified",
        "linesAdded": 5,
        "linesRemoved": 2,
        "binary": false,
        "sizeBytes": 2048,
        "contentType": "text/plain; charset=utf-8",
        "sessionId": "session-123",
        "baseSnapshot": { "kind": "snapshot", "id": "snap-base", "contentId": "ah1s:base" },
        "snapshot": { "kind": "snapshot", "id": "snap-head", "contentId": "ah1s:head" }
      },
      {
        "path": "tests/auth.test.ts",
        "status": "added",
        "linesAdded": 25,
        "linesRemoved": 0,
        "binary": false,
        "sizeBytes": 1024,
        "contentType": "text/plain; charset=utf-8",
        "sessionId": "session-123",
        "baseSnapshot": { "kind": "snapshot", "id": "snap-base", "contentId": "ah1s:base" },
        "snapshot": { "kind": "snapshot", "id": "snap-head", "contentId": "ah1s:head" }
      }
    ],
    "total": 2,
    "page": 1,
    "perPage": 50,
    "baseSnapshot": { "kind": "snapshot", "id": "snap-base", "contentId": "ah1s:base" },
    "snapshot": { "kind": "snapshot", "id": "snap-head", "contentId": "ah1s:head" }
  }
  ```

  Query parameters:
  - `status`: Filter by file status (`added`, `modified`, `deleted`, `renamed`)
  - `path`: Filter by file path (supports wildcards)
  - `snapshotId`: Optional target snapshot id or content id. Defaults to the session head.
  - `page`, `perPage`: Pagination

- `GET /api/v1/sessions/{id}/files/{filePath}` → Get detailed file information and metadata.

  A file the session did not change is described too, with `status: "unchanged"` and no line
  counts, and `…/files/content/{filePath}` serves it read-only
  ([Clickable-Identifiers.md](../Clickable-Identifiers.md) § WebUI). The path must stay inside
  the workspace: an absolute path, a `..` component or a symlink is refused (`400`), and a path
  that is not a regular file there is `404`. A finished session's file comes from its ending
  snapshot; a snapshot view's from that snapshot, never from the live workspace. The durable
  inspection bundle of a destroyed VM or devcontainer keeps only the files the session changed,
  so there an unchanged file is `404`.

  Response `200 OK`:

  ```json
  {
    "path": "src/auth.ts",
    "status": "modified",
    "linesAdded": 5,
    "linesRemoved": 2,
    "binary": false,
    "sizeBytes": 2048,
    "contentType": "text/plain; charset=utf-8",
    "sessionId": "session-123",
    "baseSnapshot": { "kind": "snapshot", "id": "snap-base", "contentId": "ah1s:base" },
    "snapshot": { "kind": "snapshot", "id": "snap-head", "contentId": "ah1s:head" }
  }
  ```

- `GET /api/v1/sessions/{id}/files/content/{filePath}` → Get raw file content from the selected/head snapshot. ☐ It answers `ETag: "sha256:<hex>"`, the whole file's version, which a UI action carries as its `baseVersion` ([UI-Actions-On-Session-Files.md](../UI-Actions-On-Session-Files.md)). Supports byte `Range` requests and returns `206 Partial Content` with `Content-Range` for satisfiable ranges, `416 Range Not Satisfiable` with `Content-Range: bytes */<size>` for unsatisfiable ranges, and `Accept-Ranges: bytes`. The response body is raw bytes, not JSON.

- `GET /api/v1/sessions/{id}/diff/{filePath}?context=3` → Get a per-file diff chunk using the M9 snapshot diff service.

  Response `200 OK`:

  ```json
  {
    "path": "src/auth.ts",
    "status": "modified",
    "diff": "@@ -10,7 +10,12 @@ function authenticate(user) {\n-  return user.isActive;\n+  if (!user) {\n+    throw new Error('User required');\n+  }\n+\n+  if (!user.isActive) {\n+    throw new Error('User not active');\n+  }\n+\n+  return true;\n",
    "linesAdded": 5,
    "linesRemoved": 2,
    "binary": false,
    "contextLines": 3,
    "sessionId": "session-123",
    "baseSnapshot": { "kind": "snapshot", "id": "snap-base", "contentId": "ah1s:base" },
    "snapshot": { "kind": "snapshot", "id": "snap-head", "contentId": "ah1s:head" }
  }
  ```

  Query parameters:
  - `context`: Context line preference echoed as `contextLines` for client compatibility (default: 3, max: 10). M11 returns the persisted unified diff chunk produced by the snapshot diff service; trimmed context, full-file inclusion, and alternate diff formats remain planned diff-viewer work.

- `GET /api/v1/sessions/{id}/diff` → Get the snapshot-backed whole-session unified diff.

  Response `200 OK`:

  ```json
  {
    "subject": { "kind": "session", "id": "session-123" },
    "from": { "kind": "snapshot", "id": "snap-base", "contentId": "ah1s:base" },
    "to": { "kind": "snapshot", "id": "snap-head", "contentId": "ah1s:head" },
    "diff": "diff --git a/src/auth.ts b/src/auth.ts\n@@ -10,7 +10,12 @@ ...",
    "stat": " src/auth.ts | 7 +++++--\n",
    "filesChanged": 2,
    "linesAdded": 30,
    "linesRemoved": 2,
    "files": [
      {
        "path": "src/auth.ts",
        "status": "modified",
        "linesAdded": 5,
        "linesRemoved": 2,
        "binary": false
      },
      {
        "path": "tests/auth.test.ts",
        "status": "added",
        "linesAdded": 25,
        "linesRemoved": 0,
        "binary": false
      }
    ]
  }
  ```

  Query parameters:
  - The M9 implementation has no query parameters; it returns the session's base-to-head unified diff. Snapshot overrides, file filters, trimmed context, full-file inclusion, split diffs, and HTML diff output remain planned diff-viewer work.

Workspace tree browsing is not exposed under `/api/v1/sessions/{id}/workspace/*`.
Clients should use the snapshot-backed session file endpoints above for task
details, and repository autocomplete/file-list endpoints for launch-form browsing.

#### Chat Sessions

Agent Harbor does **not** expose a dedicated chat API. "Online chat" sessions — for example, a transcribed conversation driven from the WebUI against a hosted model — are modeled as ordinary [Sessions](#create-task--session): they have a session id, accept follow-up prompts, emit events to the SSE stream, and can be forked along the same DAG that coding tasks use. The only difference is presentation: a chat UI lays out events as a vertical message stream rather than as an activity timeline. The shared session model gives chat the same branching, recording, and replay machinery as coding tasks for free.

The following table maps "chat operations" onto the existing session endpoints:

| Chat operation                      | Use the session endpoint                                                                                   |
| ----------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| Start a new chat                    | `POST /api/v1/tasks` (or `POST /api/v1/sessions`) with the desired agent and prompt (hosted: see below)    |
| Send a follow-up message            | [`POST /api/v1/sessions/{id}/prompt`](#send-prompt-to-existing-session)                                    |
| Stream live messages                | [`GET /api/v1/sessions/{id}/events`](#logs-and-events) (SSE; user/agent/tool events appear in order)       |
| Browse history                      | [`GET /api/v1/sessions/{id}/events/history`](#paginated-event-history)                                     |
| Branch the conversation             | `POST /api/v1/sessions/{id}/branch` or `POST /api/v1/sessions/{id}/session-branch` for timeline branches   |
| Attach files / images to a message  | Use workspace/upload APIs and reference those files from the text prompt; REST prompt bodies are text-only |
| Available models / agents catalogue | [`GET /api/v1/agents`](#capability-discovery) and [`GET /api/v1/runtimes`](#capability-discovery)          |
| Autocomplete (files, commands, …)   | [`GET /api/v1/autocomplete`](#composer-autocomplete) with `session_id` (proposed; WebUI-PRD WAC-REQ6)      |

**`POST /api/v1/sessions` in a hosted deployment.** The session is placed on a live executor of the caller's organization, serving the active team. A session bound to a task (`taskId`) prefers the executor the task already runs on. Nothing connected is `503`. `workspacePath` is a path on that executor and is not checked against the server's prefixes. The session is task-less unless `taskId` names a task; a task-less session's executor result ends the session, and it is recovered after a server restart like any placed session ([Hosted-Tenant-Isolation.md §Hosted session placement](../Hosted-Tenant-Isolation.md#hosted-session-placement)).

**`POST /api/v1/sessions` with a name.** The body may carry `name` (the session's name, a slug of [Session-Handles.md](../Session-Handles.md) SH-REQ2) and `replace` (default `false`). The store claims the name in this server's host scope when it writes the session's row; a session without one is given a generated name. A name a live session of the scope holds is refused with `409 Conflict`, the problem detail naming the session that holds it, and no session is created, unless `replace` is set, which moves the handle to the new session (SH-REQ5). An invalid name is `400`, naming the rule it broke. `POST /api/v1/tasks` does not take a name yet.

Earlier drafts of this spec proposed a parallel `/sessions/{id}/chat/*` surface with its own messages, threads, attachments, suggestions, and per-session model catalogue endpoints; that surface has been retired in favor of consolidation on the session model above. The Manager-Followup popup in the WebUI is the canonical example of this consolidation: it submits via `appendContextFile` and surfaces results through the same SSE stream the rest of the Task Details page consumes.

#### Session Timeline and Time-Travel

Status: Implemented in M12 for timeline listing, AgentHarborFS-backed session
filesystem snapshots, user moments, read-only seek views, session
branch-from-moment, session branch listing, deterministic summarization, and
recording download. `POST /api/v1/sessions/{id}/branch` remains supported for
the M10 snapshot-backed fork contract; M12 clients can use the richer sibling
`POST /api/v1/sessions/{id}/session-branch`.

Endpoints for session history navigation, branching, and time-travel functionality:

- `GET /api/v1/sessions/{id}/timeline` → Get session timeline with moments and snapshots for time-travel navigation.

  Response `200 OK`:

  ```json
  {
    "sessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "durationSec": 1234.5,
    "currentTime": 567.8,
    "recording": {
      "format": "ahr-json",
      "uri": "/api/v1/sessions/01HVZ6K9T1N8S6M3V3Q3F0X5B7/recording",
      "hasInput": true
    },
    "moments": [
      {
        "id": "m1",
        "ts": 12.34,
        "label": "git clone",
        "kind": "auto",
        "type": "tool_boundary",
        "description": "Cloned repository"
      },
      {
        "id": "m2",
        "ts": 45.67,
        "label": "tests passed",
        "kind": "manual",
        "type": "milestone",
        "description": "All tests passing"
      }
    ],
    "fsSnapshots": [
      {
        "id": "s1",
        "ts": 12.4,
        "label": "post-clone",
        "provider": "agentharborfs",
        "snapshot": {
          "id": "repo@tt-001",
          "contentId": "ah1s:...",
          "mount": "/workspace",
          "sizeBytes": 10485760,
          "createdAt": "2025-01-01T12:00:12Z"
        },
        "branchable": true
      },
      {
        "id": "s2",
        "ts": 45.7,
        "label": "tests-passed",
        "provider": "agentharborfs",
        "snapshot": {
          "id": "repo@tt-002",
          "contentId": "ah1s:...",
          "mount": "/workspace",
          "sizeBytes": 10485760,
          "createdAt": "2025-01-01T12:00:45Z"
        },
        "branchable": true
      }
    ]
  }
  ```

- `POST /api/v1/sessions/{id}/fs-snapshots` → Create a manual filesystem snapshot at current time. In a hosted deployment this route, `moments`, `checkpoint`, `seek` and the `sessionId` form of `POST /api/v1/snapshots` act on the session's executor: the snapshot is taken in the executor's own AgentHarborFS snapshot service, which holds it, the server records only its registry entry (`fs_snapshots`, provider `agentharborfs-executor`), and a seek view is materialized beside the workspace on the executor (`mountPath` is the executor's). The task diff, task milestones, `resolve-path`, the editor stash and a sub-session's named worktree run on the task's or session's executor the same way. Each answers `503 {"code": "executor_unavailable"}` when that executor is not connected, never the server's own disk, and `400` ("the executor refused the workspace path") when the workspace is not one the executor serves: outside the directories it serves session workspaces from, or one of the executor daemon's own directories, a directory inside one, or one containing one ([Executor-Enrollment.md §6.9](../Executor-Enrollment.md#69-hosted-workspace-operations)); and `400` ("the executor refused the session identity …") when the workspace's configuration names an `agent-session-user` equivalent to the executor daemon itself ([Executor-Enrollment.md §2.3.3](../Executor-Enrollment.md#233-the-identity-an-agent-session-runs-as)). On an executor that runs each session in a guest of its own (`enrollment.session-runtime = "guest"`, [Executor-Enrollment.md §3.1.1](../Executor-Enrollment.md#311-identity-domains), Batch K2c-1), every one of these acts in the session's guest and never on the executor host: they answer `404` when the session's guest has ended (the executor's `guest_session_not_found`: its session ended, `EndSession`, or passed its deadline), and `503 {"code": "executor_unavailable"}` when the executor's guest runtime is not usable or the operation is not served in a guest yet (`guest_runtime_unavailable`, `guest_session_unsupported`, `guest_session_mismatch`, `guest_protocol_mismatch`). A hosted task's or session's `workspace_path` is checked only lexically at creation (absolute as `/…` or `C:\…`, no `..` component, no control character; otherwise `400`), since the server does not know which directories the executor serves. The session file and diff routes' local git fallback (a session with no executor placement) and the `workspacePath` list filters still answer `501` ([Hosted-Tenant-Isolation.md §The server's own filesystem](../Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).

  Request:

  ```json
  {
    "label": "manual-snapshot",
    "description": "User-requested snapshot for time-travel branching"
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "s3",
    "ts": 123.45,
    "label": "manual-snapshot",
    "provider": "agentharborfs",
    "snapshot": {
      "id": "repo@tt-003",
      "contentId": "ah1s:...",
      "mount": "/workspace",
      "sizeBytes": 10485760,
      "createdAt": "2025-01-01T12:02:03Z"
    },
    "branchable": true
  }
  ```

- `POST /api/v1/sessions/{id}/moments` → Create a manual session moment at current time.

  Request:

  ```json
  {
    "label": "checkpoint",
    "description": "Manual checkpoint for time-travel",
    "type": "milestone"
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "m3",
    "ts": 123.45,
    "label": "checkpoint",
    "kind": "moment",
    "type": "milestone",
    "fsSnapshotId": "s3",
    "snapshotId": "s3"
  }
  ```

- `POST /api/v1/sessions/{id}/checkpoint` → Create a named checkpoint for the session. This records a manual moment and a filesystem snapshot using the same snapshot-backed timeline model as `POST /api/v1/sessions/{id}/moments`.

- `POST /api/v1/sessions/{id}/seek` → Seek session player to a specific timestamp or snapshot for inspection.

  Request:

  ```json
  {
    "ts": 45.67,
    "fsSnapshotId": "s2",
    "mountReadonly": true,
    "pausePlayer": true
  }
  ```

  Response `200 OK`:

  ```json
  {
    "seekTime": 45.67,
    "fsSnapshotId": "s2",
    "snapshotId": "s2",
    "mountPath": "/tmp/ah-seek-01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "playerPaused": true,
    "workspaceView": "readonly",
    "snapshot": {
      "kind": "snapshot",
      "id": "s2",
      "contentId": "ah1s:..."
    }
  }
  ```

- `POST /api/v1/sessions/{id}/session-branch` → Create a new session branch from a timestamp or snapshot.

  Request:

  ```json
  {
    "fromTs": 45.67,
    "fsSnapshotId": "s2",
    "name": "fix-auth-alternative",
    "injectedMessage": "Try a different approach to fix the authentication logic",
    "autoSummarize": true
  }
  ```

  Response `201 Created`:

  ```json
  {
    "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "name": "fix-auth-alternative",
    "parentSessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
    "parentSessionIds": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
    "branchFromTs": 45.67,
    "fsSnapshotId": "s2",
    "injectedMessageId": "msg-01HVZ6K9T1N8S6M3V3Q3F0X5B9",
    "workspaceMount": "/tmp/ah-branch-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
    "status": "queued",
    "snapshotId": "s2",
    "branchId": "branch-01HVZ6K9",
    "baseSnapshot": { "kind": "snapshot", "id": "s2", "contentId": "ah1s:..." },
    "headSnapshot": { "kind": "snapshot", "id": "s2", "contentId": "ah1s:..." }
  }
  ```

- `GET /api/v1/sessions/{id}/fs-snapshots` → List all filesystem snapshots for the session.

  Response `200 OK`:

  ```json
  {
    "snapshots": [
      {
        "id": "s1",
        "ts": 12.4,
        "label": "post-clone",
        "provider": "agentharborfs",
        "snapshot": {
          "id": "repo@tt-001",
          "contentId": "ah1s:...",
          "mount": "/workspace",
          "sizeBytes": 10485760,
          "createdAt": "2025-01-01T12:00:12Z"
        },
        "branchable": true,
        "usedInBranches": ["01HVZ6K9T1N8S6M3V3Q3F0X5B8"]
      }
    ],
    "total": 1,
    "snapshotsDisabled": false
  }
  ```

  `snapshotsDisabled` is `true` when the session runs with filesystem snapshots disabled (`--fs-snapshots disable`, recorded as `fs_snapshots` in its `session_metadata` event), so an empty list can say why it is empty; a client must not infer it. A direct session's snapshots are answered by its origin over the daemon reverse stream (`fsSnapshots` request, § Daemon channel), `503 origin_unreachable` while it cannot be reached.

  Query parameters:
  - `branchable`: Filter for snapshots that can be used for branching (default: true)
  - `limit`: Maximum snapshots to return (default: 50, max: 200)

- `POST /api/v1/sessions/{id}/summarize` → Generate a short summary name for a session or branch.

  Request:

  ```json
  {
    "prompt": "Fix JWT auth refactor",
    "maxLength": 32,
    "style": "kebab-case"
  }
  ```

  Response `200 OK`:

  ```json
  {
    "summary": "fix-jwt-auth-refactor",
    "confidence": 0.85,
    "alternatives": ["checkpoint", "tests passed"]
  }
  ```

  Notes:
  - `style: "kebab-case"` returns a deterministic lowercase slug suitable for
    branch names.
  - `style: "title"` returns title-cased text. Other styles return normalized
    plain text.

- `GET /api/v1/sessions/{id}/branches` → List all session branches (sub-sessions).

  Response `200 OK`:

  ```json
  {
    "branches": [
      {
        "id": "01HVZ6K9T1N8S6M3V3Q3F0X5B8",
        "name": "jwt-auth-refactor",
        "parentSessionId": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "parentSessionIds": ["01HVZ6K9T1N8S6M3V3Q3F0X5B7"],
        "momentId": "m2",
        "snapshotId": "s2",
        "branchId": "branch-01HVZ6K9",
        "workspaceMount": "/tmp/ah-branch-01HVZ6K9T1N8S6M3V3Q3F0X5B8",
        "status": "queued"
      }
    ],
    "total": 1
  }
  ```

- `GET /api/v1/sessions/{id}/recording?startTime=0&endTime=100` → Get session recording data for playback.

  Response `200 OK`:

  Headers include `Content-Type: application/json`, `Content-Disposition:
attachment; filename="session-{id}-recording.json"`,
  `X-AH-Recording-Format: ahr-json`, `X-AH-Recording-Event-Count`, and
  `X-AH-Recording-Moment-Count`.

  ```json
  {
    "format": "ahr-json",
    "events": [
      { "ts": 12.34, "stream": "tool_use", "data": "Tool started: shell" },
      { "ts": 45.67, "stream": "status", "data": "Status: completed" }
    ],
    "moments": [
      {
        "ts": 12.34,
        "id": "m1",
        "label": "git clone"
      }
    ]
  }
  ```

  Query parameters:
  - `startTime`: Start time in seconds (default: 0)
  - `endTime`: End time in seconds (default: session duration)
  - `format`: `ahr` answers with the session's `events.ahr` byte for byte instead (`Content-Type: application/vnd.ah.ahr`, `X-AH-Recording-Format: ahr`, `Content-Disposition: attachment; filename="session-{id}.ahr"`), read after flushing the session's AHR writer so it ends at a block boundary; `startTime` and `endTime` do not apply. It is what `ah session resume {id} --agent …` resumes from ([Fleet-Session-Archive.md §5](../Fleet-Session-Archive.md#5-resume)). `404` names the session when it is not the tenant's, and says so when it has no recording; any other value is `400`. An enrolled executor's recording-upload token (`Authorization: AhRecordingToken`) is admitted here only with exactly `format=ahr`, and only for the session that the continuation the token names continues, while that continuation is placed on the token's executor and its run has not ended (`403` otherwise): the download an executor makes to resume an archived session on behalf of `POST /api/v1/sessions/{id}/continuations/launch`.

The canonical file-content path is
`GET /api/v1/sessions/{id}/files/content/{filePath}` as documented in
[File Operations and Diffs](#file-operations-and-diffs). Session-scoped
workspace info/download/snapshot routes are not registered; clients should use
`GET /api/v1/sessions/{id}`, the AgentHarborFS snapshot endpoints, and the
workspace-preparation endpoints below instead.

> **IDE launch is not a REST concern.** Opening an editor on the user's machine is intrinsically local: only the user's local OS, AH daemon, or browser can spawn a process there, and a remote/hosted server has no way to reach across the network to do so. The WebUI's "Open IDE" button is therefore wired to the [`agent-harbor://` URL scheme](../Handling-AH-URL-Scheme.md), not to a REST endpoint. The WebUI synthesizes the deep link from the session's metadata (workspace path, executor host, devcontainer config) — all of which is already available via `GET /api/v1/sessions/{id}`. In local mode the `agent-harbor://` handler (the Agent Harbor app) resolves the URL and launches the IDE, reading the session's machine and folder from the user's daemon rather than from the link ([Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md) § "Opening the session's workspace in an editor", AUL-REQ3, proposed); in remote/hosted mode the WebUI shows the SSH / Remote-Containers connection commands the user can paste locally. No server-side handler exists or is planned.

#### Tool Execution Pipelines

> **Status: Planned (unimplemented as of 2026-05).** The three endpoints below (`pipelines`, `steps`, `steps/.../stream`) are not yet handled by `ah-rest-server`. Per-step pipeline metadata is not captured today either: the `REC_PIPELINE_*` records `ah-agent-record.md` describes do not exist in the code (checked 2026-11-24). The per-stage counts the activity feed draws come from the `tool_result` event's `pipeline_stages` ([Command-Execution-Tracing.md CET-REQ2 – CET-REQ7](../Command-Execution-Tracing.md#pipeline-byte-counts), proposed). Clients that need pipeline inspection should consume the raw `events.ahr` file or the SSE `tool_execution` events until this surface is implemented.

`ah agent record` captures shell pipelines (`cmd1 | cmd2 | …`) with per-step metadata. These REST endpoints expose that metadata so clients can inspect individual steps, stream their output, or present richer UI (e.g., per-step menus).

- `GET /api/v1/sessions/{sessionId}/executions/{executionId}/pipelines`

  Lists every pipeline observed during the execution. Supports filtering via `commandContains`, `startedAfter`, `endedBefore`, `page`, and `perPage`.

  Response `200 OK`:

  ```json
  {
    "pipelines": [
      {
        "pipelineId": "pipe-01HVZ6…",
        "startedAt": "2025-02-01T12:35:00Z",
        "endedAt": "2025-02-01T12:35:05Z",
        "bytes": { "stdout": 8192, "stderr": 0 },
        "steps": [
          {
            "stepId": "pipe-01HVZ6…:1",
            "command": "npm run build",
            "stdoutBytes": 4096,
            "stderrBytes": 0
          },
          {
            "stepId": "pipe-01HVZ6…:2",
            "command": "grep ERROR",
            "stdoutBytes": 4096,
            "stderrBytes": 0
          }
        ]
      }
    ]
  }
  ```

- `GET /api/v1/sessions/{sessionId}/executions/{executionId}/pipelines/{pipelineId}/steps/{stepId}`

  Returns detailed metadata for a single step (argv, PID, timestamps, stdout/stderr/input byte counts, byte-range anchors into the session `.ahr` file).

- `GET /api/v1/sessions/{sessionId}/executions/{executionId}/pipelines/{pipelineId}/steps/{stepId}/stream`

  Streams stdout or stderr for the selected step. Query parameters:
  - `stream`: `stdout` or `stderr` (required)
  - `follow`: `true|false` (default `false`). When `true`, the server keeps streaming live bytes until the step exits; otherwise it emits the recorded bytes and closes.

  Streams use SSE (same transport as `/logs`), include base64-encoded byte chunks plus timestamps, and respect tenant redaction policies.

#### Event Ingestion (leader → server)

The server does not initiate any connections to executors. Multi‑OS execution (sync‑fence, run‑everywhere) is performed by the leader over SSH. For connectivity, clients use the server’s HTTP CONNECT tunnel to reach each executor’s local sshd, as defined in Executor‑Enrollment. To keep the UI and automations informed, the leader pushes timeline events to the server.

- Control‑plane event flow: Session timeline events (`fence*`, `host*`, etc.) are delivered over the QUIC control channel from the leader to the server and rebroadcast on the session SSE stream. No REST ingestion endpoint is exposed for these events.
- Identity and order: every event carries `seq` and `ts` ([schema](../Schemas/session-events.schema.json)). `seq` numbers the leader's events of one session from 0, one per event, in the order the leader produced them. The server stores an event once per session and `seq`, so an event the leader sends again after a reconnect is a duplicate and is dropped, orders the timeline by `seq`, and acknowledges the highest `seq` it has stored without a gap. A leader that reconnects or restarts resumes after that acknowledged `seq`.

Accepted event types (minimum set):

```json
{ "type": "followersCatalog", "hosts": [{"name":"win-01","os":"windows","tags":["os=windows"]}], "seq": 0, "ts": "..." }
{ "type": "fenceStarted",  "snapshotId": "snap-01H...", "seq": 1, "ts": "...", "origin": "leader", "transport": "ssh" }
{ "type": "fenceResult",   "snapshotId": "snap-01H...", "hosts": {"win-01": {"state": "consistent", "tookMs": 842}}, "seq": 2, "ts": "..." }
{ "type": "hostStarted",    "host": "mac-02", "seq": 3, "ts": "..." }
{ "type": "hostLog",        "host": "win-01", "stream": "stdout", "message": "Running tests...", "seq": 4, "ts": "..." }
{ "type": "hostExited",     "host": "mac-02", "code": 0, "seq": 5, "ts": "..." }
{ "type": "summary",        "passed": ["mac-02","lin-03"], "failed": ["win-01"], "seq": 6, "ts": "..." }
{ "type": "note",           "message": "optional annotation", "seq": 7, "ts": "..." }
```

#### Capability Discovery

- `GET /api/v1/agents` → List supported agent types and configurable options.
  - Response:

  ```json
  {
    "items": [
      {
        "type": "openhands",
        "versions": ["latest"]
      },
      {
        "type": "claude-code",
        "versions": ["latest"]
      }
    ]
  }
  ```

  - **Note on Experimental Features**: The server controls which experimental agents are available based on its own configuration. Client experimental feature flags have no effect on the catalog returned by this endpoint.

- `GET /api/v1/runtimes` → Available runtime kinds and images/templates.
  - Response:

  ```json
  {
    "items": [
      {
        "type": "devcontainer",
        "images": ["ghcr.io/acme/base:latest"],
        "paths": [".devcontainer/devcontainer.json"]
      },
      { "type": "local", "sandboxProfiles": ["disabled", "local"] }
    ]
  }
  ```

- `GET /api/v1/executors` → Execution hosts (terminology aligned with CLI.md).
  - Response entries include: `id`, `os`, `arch`, `snapshotCapabilities` (e.g., `zfs`, `btrfs`, `overlay`, `copy`), and health.
  - Each entry also carries `capabilities`, the **machine-matchable** projection an agent selects a target with (`ah executor list`, [CLI/executor.md](../CLI/executor.md)): `os`, `arch`, `snapshotProviders`, `sandboxProfiles`, `entitled`, and `entitlementReason` when `entitled` is false. `os` and `arch` are **omitted** here when the server holds no durable evidence of the executor's platform — the display-only `os`/`arch` strings beside them carry the literal `"unknown"` for compatibility, and an absent field is the only rendering of "we do not know" a matcher cannot misread as a value. `entitlementReason` is one of `no-fleet-entitlement`, `other-organization`, `owned-by-another-principal`, so an executor that is visible and unusable says which.
  - The response envelope carries `entitlement`, which makes an empty `items` legible: `{"status": "entitled"}` means the fleet really is that size, and `{"status": "not-entitled", "missingEntitlement": "org.view", "role": "<role>"}` means the caller may not enumerate it and the list says nothing about how many executors exist. `total` is `0` for an unentitled caller, because a count is what the refusal withholds. The two have opposite remedies (enroll a machine, versus obtain membership), and collapsing them to an empty array is what this field exists to prevent.
  - Each entry carries `sessionRoot`, the informational session-root label ([Executor-Enrollment.md §3.1.1](../Executor-Enrollment.md#311-identity-domains)): whether the account the executor runs agent sessions as can become root, as the executor reported it in its `Hello` (`access` is `yes`, `no` or `unknown`, plus `account`, `via` and `detail` when known). An executor that reports nothing, including one that predates the label, reads `{"access": "unknown"}`. It is outside `capabilities` because nothing matches or places on it, and it is the executor's own unverified claim.
  - Entries backed by a live enrollment also carry `source`: `"operator"` for a host enrolled with the unattended `ah login` ([Executor-Enrollment.md §2.3](../Executor-Enrollment.md)), `"auto"` for one the signed-in user's per-user daemon enrolled on their behalf ([§2.4.4](../Executor-Enrollment.md#244-source--auto-rows-are-daemon-owned)). The field is absent when the server holds no durable evidence either way.
  - Long‑lived executors:
    - Executors register with the Remote Service when `ah serve` starts and send heartbeats including overlay status and addresses (MagicDNS/IP).
    - The `GET /executors` response includes `overlay`: `{ provider, address, magicName, state }` and `controller` hints (typically `server`).

- `GET /api/v1/executors?features=<names>` → the feature-filtered view of the same route ([Executor-Enrollment.md §"REST endpoints"](../Executor-Enrollment.md)), which answers `{"executors": [ids]}` and has no field for a verdict. It therefore refuses an unentitled caller with `403` naming `org.view` rather than with an empty array: both arms of `GET /api/v1/executors` apply the fleet entitlement, because it is a property of the route and not of one of its code paths.

- `POST /api/v1/branches?executorId=<id>` → the executor a branch is for (`ah branch create --executor`). Optional; a target that is not an executor the caller may use is refused with `400` naming it, **before** the branch is provisioned. The authority is the union of the in-memory host registry and the durable BYO gateway leases — the same set `GET /api/v1/executors` lists — so this route cannot refuse a target the caller was just shown.

- `GET /api/v1/executors/fleet-availability` → Check current fleet availability for multi-OS task planning.

  Response `200 OK`:

  ```json
  {
    "summary": {
      "available": { "linux": 2, "macos": 1, "windows": 0 },
      "busy": { "linux": 1, "macos": 0, "windows": 1 },
      "offline": { "linux": 0, "macos": 0, "windows": 0 }
    },
    "hosts": [
      {
        "name": "linux-build-01",
        "os": "linux",
        "arch": "x86_64",
        "status": "available",
        "tags": ["os=linux", "arch=x86_64", "has-zfs"],
        "snapshotCapabilities": ["zfs", "overlay"],
        "lastSeen": "2025-01-01T12:00:00Z"
      },
      {
        "name": "linux-build-02",
        "os": "linux",
        "arch": "x86_64",
        "status": "busy",
        "currentSession": "01HVZ6K9T1N8S6M3V3Q3F0X5B7",
        "tags": ["os=linux", "arch=x86_64"],
        "snapshotCapabilities": ["btrfs", "overlay"],
        "lastSeen": "2025-01-01T12:00:00Z"
      },
      {
        "name": "macos-arm64-01",
        "os": "macos",
        "arch": "arm64",
        "status": "available",
        "tags": ["os=macos", "arch=arm64"],
        "snapshotCapabilities": ["overlay", "copy"],
        "lastSeen": "2025-01-01T12:00:00Z"
      },
      {
        "name": "windows-11-01",
        "os": "windows",
        "arch": "x86_64",
        "status": "busy",
        "currentSession": "01HVZ6K9T1N8S6M3V3Q3F0X5C8",
        "tags": ["os=windows", "arch=x86_64"],
        "snapshotCapabilities": ["copy"],
        "lastSeen": "2025-01-01T12:00:00Z"
      }
    ],
    "canSatisfy": {
      "description": "Check if a fleet shape can be satisfied",
      "example": "POST /api/v1/executors/fleet-availability/check"
    }
  }
  ```

  Query parameters:
  - `os`: Filter by OS (comma-separated: `linux,macos`)
  - `status`: Filter by status (`available`, `busy`, `offline`)
  - `tag`: Filter by tag (repeatable: `tag=has-zfs&tag=arch=x86_64`)

- `POST /api/v1/executors/fleet-availability/check` → Validate if a fleet shape can be satisfied without creating a task.

  Request:

  ```json
  {
    "shape": {
      "linux": { "min": 1, "max": 2 },
      "macos": { "min": 1, "max": 1 },
      "windows": { "min": 0, "max": 1 }
    },
    "requiredHosts": ["linux-build-01"],
    "optionalHosts": ["windows-11-01"]
  }
  ```

  Response `200 OK` (can be satisfied):

  ```json
  {
    "canSatisfy": true,
    "proposedAssignment": {
      "leader": { "name": "linux-build-01", "os": "linux" },
      "followers": [{ "name": "macos-arm64-01", "os": "macos", "assignment": "shape" }]
    },
    "unassigned": {
      "optional": ["windows-11-01"]
    }
  }
  ```

  Response `200 OK` (cannot be satisfied):

  ```json
  {
    "canSatisfy": false,
    "unmet": [{ "os": "macos", "required": 1, "available": 0 }],
    "unavailableHosts": [
      { "name": "macos-arm64-01", "reason": "busy", "currentSession": "01HVZ..." }
    ]
  }
  ```

  This endpoint allows clients to validate fleet requirements before submitting a task, enabling better UX (e.g., showing which executors are needed and available).

#### Repository Branches

- `GET /api/v1/repositories/{id}/branches` → List branches for a specific repository.

  Response `200 OK`:

  ```json
  {
    "repositoryId": "repo_001",
    "branches": [
      {
        "name": "main",
        "is_default": true,
        "last_commit": "a1b2c3d4..."
      },
      {
        "name": "develop",
        "is_default": false,
        "last_commit": "e5f6g7h8..."
      },
      {
        "name": "feature/auth",
        "is_default": false,
        "last_commit": "i9j0k1l2..."
      }
    ]
  }
  ```

  The server retrieves branch information by querying the local VCS repository associated with the given repository ID. Results may be cached to improve performance for repeated queries.

#### Repository Files

- `GET /api/v1/repositories/{id}/files` → List files tracked by VCS for a specific repository.

  Response `200 OK`:

  ```json
  {
    "repositoryId": "repo_001",
    "files": [
      {
        "path": "src/main.rs",
        "detail": "Tracked file"
      },
      {
        "path": "Cargo.toml",
        "detail": "Tracked file"
      },
      {
        "path": "README.md",
        "detail": "Tracked file"
      }
    ]
  }
  ```

  The server retrieves file information by running VCS commands (e.g., `git ls-files`) on the local repository associated with the given repository ID. Files are streamed incrementally to avoid large response payloads.

#### Repository Autocomplete

- `GET /api/v1/repositories/{id}/autocomplete?q={query}&types={types}&limit={limit}&include_hidden={bool}&current_path={path}` → Unified autocomplete for files, workflows, workspace terms, absolute paths, and commands.

  This endpoint provides context-aware completion for all autocomplete triggers used in the WebUI and TUI interfaces. It performs repository file/workflow/term lookup, immediate-child filesystem path completion, `$PATH` executable discovery, and known subcommand suggestions.

  Query parameters:
  - `q`: Search query string (partial file path, workflow name, command, or term)
  - `types`: Comma-separated list of result types to include (default: `files,workflows`)
    - `files`: Repository files with recursive fuzzy matching (for `@` trigger)
    - `workflows`: Workflow definitions from `.agents/workflows/`
    - `workspace-terms`: Indexed dictionary of workspace terms (for free-text completion)
    - `paths`: OS absolute paths with immediate-children completion (for `/` or `~` trigger)
    - `commands`: `$PATH` executables and known subcommands (for `` ` `` trigger)
  - `limit`: Maximum number of results per type (default: 10, max: 50)
  - `include_hidden`: Include hidden files/directories (default: `false` for `paths`, `true` for `files`)
  - `current_path`: Current directory path for resolving relative paths (used with `paths` type)

  Response `200 OK`:

  ```json
  {
    "repositoryId": "repo_001",
    "query": "auth",
    "files": [
      {
        "path": "src/auth/login.ts",
        "type": "file",
        "basename": "login.ts",
        "relevanceScore": 0.95
      },
      {
        "path": "src/auth/",
        "type": "directory",
        "basename": "auth",
        "relevanceScore": 0.93
      }
    ],
    "workflows": [
      {
        "name": "auth-setup",
        "path": ".agents/workflows/auth-setup.yaml",
        "description": "Configure authentication for the project",
        "relevanceScore": 0.9
      }
    ],
    "workspace-terms": [
      {
        "term": "authentication",
        "context": "common workspace term",
        "relevanceScore": 0.88
      },
      {
        "term": "authorize",
        "context": "function name",
        "relevanceScore": 0.85
      }
    ],
    "paths": [
      {
        "path": "/usr/local/bin/auth-tool",
        "type": "file",
        "basename": "auth-tool",
        "relevanceScore": 1.0
      }
    ],
    "commands": [
      {
        "command": "auth",
        "subcommands": ["login", "logout", "refresh"],
        "description": "Authentication CLI tool",
        "relevanceScore": 1.0
      },
      {
        "command": "authenticate",
        "subcommands": [],
        "description": "Authenticate user credentials",
        "relevanceScore": 0.87
      }
    ]
  }
  ```

  Response fields by type:

  **`files`** (recursive workspace search):
  - `path`: File path relative to repository root
  - `type`: `file` or `directory`
  - `basename`: Filename or directory name (used for ranking)
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`workflows`**:
  - `name`: Workflow name derived from filename (without extension)
  - `path`: Full path to the workflow file
  - `description`: Description extracted from YAML metadata (if present)
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`workspace-terms`** (indexed dictionary):
  - `term`: Suggested term (prefix-matched, case-insensitive)
  - `context`: Source context (e.g., "function name", "variable", "common term")
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`paths`** (OS filesystem, immediate children only):
  - `path`: Absolute path
  - `type`: `file` or `directory`
  - `basename`: Name of file/directory
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  **`commands`** (shell command palette):
  - `command`: Canonical command name (no aliases)
  - `subcommands`: Available subcommands (empty array if none)
  - `description`: Optional command description when supplied by a shell or provider; `null` for plain `$PATH` entries and built-in subcommand-table entries
  - `relevanceScore`: Match relevance from 0.0 to 1.0

  Matching algorithms by type:
  - **`files`**: Fuzzy matching (Nucleo) against full relative path, basename-focused ranking
  - **`workflows`**: Fuzzy matching against workflow name and path
  - **`workspace-terms`**: Prefix-only matching, case-insensitive
  - **`paths`**: Prefix-based per path segment, case-insensitive, respects segment boundaries
  - **`commands`**: Prefix-only matching, case-sensitive, command tokens only

  Ranking priorities (all types):
  1. Exact matches (highest score)
  2. Prefix matches
  3. Substring matches in basename/name
  4. Substring matches in full path
  5. Fuzzy character sequence matches (lowest score)

  Status (2026-11-25, branch `ux-gaps`): built as described, with the
  composers' shared matcher (`crates/ah-composer-complete`, also the TUI
  dashboard's): `files` lists the tracked files and their directories,
  ranked by the Nucleo fuzzy match with the basename bonus, and
  `include_hidden: false` leaves out every path with a dot segment;
  `workflows` lists every workflow file of `.agents/workflows/` (scripts,
  `.txt`, `.yaml`/`.yml`) with its description; `workspace-terms` carries
  `context: "workspace term"` and the response's `workspaceTermsGhost`
  (`{shared, shortest}`); `commands` adds the shell builtins, each with its
  description; on a single-user server `paths` completes any directory and
  `~` (a shared server keeps the repository-root rule). `types` is still
  matched by substring. This route stays for repository browsing; composers
  use [Composer Autocomplete](#composer-autocomplete).

  Results within each category are sorted by `relevanceScore` in descending order. This endpoint is optimized for low latency (target: sub-50ms response time) to support real-time autocomplete.

  Performance characteristics:
  - `files`: Incremental refinement with ~30ms debounce, results from cached filesystem scan
  - `workspace-terms`: Instant (in-memory index lookup)
  - `paths`: Immediate children only (no recursive scan), results from OS filesystem API
  - `commands`: PATH executable scan plus built-in subcommand table; clients may cache and debounce requests locally

#### Composer Autocomplete

Built (2026-11-25, branch `ux-gaps`; operator, 2026-11-24: "It's quite possible that the auto-complete
is more developed in the TUI dashboard. Most of its logic shuold exists in the
server. The REST API related to it must be feature complete"). The completion
of every prompt composer (the WebUI's, the TUI's in remote mode, the editor
integrations' `ah autocomplete`): the server tokenizes, sources, ranks and
builds each replacement and the ghost text, so a client only shows and
edits. Its behaviour by mode is [WebUI-PRD.md → WAC-REQ2](../WebUI-PRD.md#wac-req2-the-mode-decides-what-is-offered-and-what-it-completes-against).

- `GET /api/v1/autocomplete` → `ComposerAutocompleteResponse`.

  Query parameters:
  - The token, in one of two forms (both, or neither, is `400`):
    - `trigger` (`at`, `slash`, `backtick`, `term`) and `needle` (the text
      after the trigger up to the caret, the trigger excluded);
    - `line` and `cursor` (UTF-16 code units into `line`, default its end):
      the server finds the token with the rules of
      [`ah autocomplete`](../CLI/completion.md#ah-autocomplete) (a trigger
      only at a token start: the line's start, or after whitespace, `"` or
      `'`; an odd number of backticks before the cursor is a `backtick`
      token; `//` is no token) and answers `trigger: null` with no items when
      the cursor is on none, so a client may call it on every keystroke.
  - What it completes against, exactly one of (none, or two, is `400`):
    - `repository_id` (an id of `GET /api/v1/repos`), with optional `branch`
      (default: the repository's default branch): a new task's checkout;
    - `session_id`: a running (or ended) session's own workspace, its
      AgentHarborFS branch when it has one, else its checkout, so the files
      the agent added or changed are completed;
    - `workspace_id`: a new conversation that names no repository: the
      workspace's primary repository, else the most recently used
      repository of the caller's scope.
  - `mode`: `new-task` or `session` (default: `session` with `session_id`,
    else `new-task`). `session` requires `session_id`.
  - `limit`: rows (default 25, max 50).

  What each trigger offers, by mode:

  | `trigger`  | `new-task`                                                                                                                                                                            | `session`                                                                                                                                   |
  | ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
  | `at`       | the checkout's VCS-tracked files and their directories; needle ≥ 1 character                                                                                                          | the session workspace's files (tracked and those the agent created), `detail: "added in this session"` on the agent's additions             |
  | `slash`    | the repository's workflows: every workflow the workflow runtime recognises in `.agents/workflows/` (scripts, `.txt` and `.yaml`), `detail` its description                            | the agent's commands first (the session's harness's slash commands from its agent catalog entry, `kind: agent-command`), then the workflows |
  | `backtick` | `$PATH` executables of the executor the task will run on, shell builtins, and the subcommand table (git, cargo, npm, yarn, pnpm, docker); `detail` the description or the subcommands | `422` `trigger-not-offered`: a session is not a shell                                                                                       |
  | `term`     | workspace terms (the `WorkspaceTermsEnumerator` of the checkout), needle ≥ 2 characters                                                                                               | the same, of the session's workspace                                                                                                        |

  Matching and ranking (the TUI dashboard's, so every client ranks alike):
  - `at`: Nucleo fuzzy (`CaseMatching::Ignore`, `Normalization::Smart`,
    `AtomKind::Fuzzy`) over the full path, max'd with the basename's score
    plus 32; ties by the shorter path. Needles of 1–2 characters use path
    prefix candidates, longer ones a trigram prefilter.
  - `slash`: fuzzy over the command's or workflow's name.
  - `backtick`: case-sensitive prefix over command names; shell-sourced
    entries first, then the longer prefix match, then the shorter name.
  - `term`: case-insensitive prefix; the exact-case prefix first, then the
    shorter term, then alphabetical.

  Response `200 OK`:

  ```json
  {
    "trigger": "at",
    "needle": "autoc",
    "tokenStart": 12,
    "tokenEnd": 18,
    "mode": "session",
    "items": [
      {
        "label": "webui/shared/src/viewmodel/autocomplete-vm.ts",
        "replacement": "@webui/shared/src/viewmodel/autocomplete-vm.ts",
        "kind": "workspace-file",
        "detail": null,
        "score": 276,
        "keepOpen": false
      },
      {
        "label": "crates/ah-tui/src/view_model/autocomplete/",
        "replacement": "@crates/ah-tui/src/view_model/autocomplete/",
        "kind": "directory",
        "detail": null,
        "score": 240,
        "keepOpen": true
      }
    ],
    "ghost": { "shared": "", "shortest": "webui/shared/src/viewmodel/autocomplete-vm.ts" },
    "indexing": false
  }
  ```

  - `items[].replacement` includes the trigger: a client replaces the whole
    token with it (the `ah autocomplete` contract). A directory ends with `/`
    and has `keepOpen: true`; so has a command with subcommands (its
    replacement drops the closing backtick and ends with a space).
  - `items[].kind`: `workspace-file`, `file`, `directory`, `workflow`,
    `agent-command`, `command`, `term`.
  - `tokenStart`/`tokenEnd`: the span a replacement takes in `line`; `null`
    in the `trigger`/`needle` form.
  - `ghost`: the continuation every item shares after the typed token, then
    the rest of the shortest item; `null` when none.
  - `indexing`: the file or term index of the context is still being built;
    the list may grow, and a client asks again after a short delay.

  Errors (problem details): `400` for a malformed token or context; `404`
  `repository-not-found` or `session-not-found` (outside the caller's scope
  too); `422` `trigger-not-offered` (`backtick` in `session` mode); `409`
  `session-workspace-unavailable` when the session's workspace is gone (the
  client falls back to its repository).

  Performance: sub-50 ms at the p95 for `at` on a warm index; a client
  debounces ~30 ms and aborts the previous request.

- Contract types (`crates/ah-rest-api-contract`, camelCase serde, to add):
  `ComposerAutocompleteQuery { trigger?, needle?, line?, cursor?, mode?,
repositoryId? (repository_id), branch?, sessionId? (session_id),
workspaceId? (workspace_id), limit? }`;
  `ComposerAutocompleteTrigger = at | slash | backtick | term`;
  `ComposerMode = new-task | session`;
  `ComposerAutocompleteItem { label, replacement, kind:
ComposerAutocompleteItemKind, detail?, score: f64, keepOpen: bool }`;
  `ComposerAutocompleteItemKind = workspace-file | file | directory |
workflow | agent-command | command | term`;
  `ComposerGhostText { shared, shortest }`;
  `ComposerAutocompleteResponse { trigger: Option<ComposerAutocompleteTrigger>,
needle, tokenStart: Option<u32>, tokenEnd: Option<u32>, mode, items,
ghost: Option<ComposerGhostText>, indexing: bool }`. The TypeScript mirror
  is `js-libs/rest-client/src/types.ts` (`ComposerAutocomplete*`).

- Status: served (`crates/ah-rest-server/src/handlers/composer.rs`, tests
  `crates/ah-rest-server/tests/composer_autocomplete.rs`). Where it departs
  from the text above:
  - `branch` is accepted, and the files are those of the repository's
    current checkout;
  - `workspace_id` completes against the repository of the caller's newest
    session that names one of the scope's repositories, else the newest
    registered repository (no workspace-to-repository mapping exists yet);
  - the file index is built on request and kept 5 s, so `indexing` is
    `false` for files; for terms it says whether the term index is still
    being built;
  - the agent's commands come from a table of each harness's slash commands
    (`ah-composer-complete` `agent_commands`; Claude Code, Codex, Gemini and
    Qwen, OpenCode, Copilot), not from the agent itself.

#### Prompt History

Built (2026-11-25, branch `ux-gaps`; operator, 2026-11-24, as above). The operator's earlier prompts
where a composer sends, for ↑ in an empty composer (Task-Entry-TUI-PRD §3.1
`keys:history-prev`; WebUI-PRD WAC-REQ4).

- `GET /api/v1/prompt-history?mode=&repository_id=&session_id=&workspace_id=&limit=`
  → `PromptHistoryResponse { items: [{ text, at, sessionId? }] }`, newest
  first, consecutive duplicates collapsed, `limit` default 50 (max 200). In
  `session` mode (`session_id` required) the caller's messages to that
  session; in `new-task` mode the caller's task prompts and new-conversation
  messages, of the repository or workspace when one is named, else all of the
  caller's. Only the caller's own prompts are returned, read from the session
  records the server already keeps (no new capture).
- Contract types: `PromptHistoryQuery { mode?, repositoryId?, sessionId?,
workspaceId?, limit? }`, `PromptHistoryItem { text, at, sessionId? }`,
  `PromptHistoryResponse { items }`.
- Status: served (`handlers/composer.rs` `prompt_history`). A session's
  messages are its `user_input` events of type `text` (the caller's, when
  the event names a user); "the caller's" task prompts are the sessions
  whose task the caller created, and every session on a single-user server,
  which records no user. A `workspace_id` does not narrow the list yet.

#### Starting Points

Starting points are pre-prepared workspace baselines that a task can launch from — typically a `clean-clone` of a repository at a specific commit, or a `clean-build` baseline where setup commands (dependency installation, code generation) have already run. Reusing a baseline avoids paying setup time on every task launch and improves benchmark reproducibility. The full design lives in [Session-Starting-Points.md](../Session-Starting-Points.md); this section is the REST contract.

The endpoints require a `StartingPointProvider` to be configured on the server; deployments without one will see `501 Not Implemented`.

- `POST /api/v1/starting-points` → create a new starting point.

  Request:

  ```json
  {
    "repoUrl": "https://github.com/example/repo.git",
    "commit": "main",
    "buildCommand": "just setup && just build",
    "kind": "clean-build"
  }
  ```

  Field semantics:
  - `kind`: one of `clean-clone` (raw clone of `repoUrl` at `commit`), `clean-build` (clone + run `buildCommand` once, snapshot result), `dirty` (capture an existing working tree — currently rejected with `400`; CLI-only for now).
  - `commit`: defaults to `"HEAD"` when omitted. Accepts branch names, tags, or SHAs.
  - `buildCommand`: only meaningful for `clean-build`. Ignored for `clean-clone`.

  Response `200 OK`:

  ```json
  {
    "id": "sp-01HVZ6K9T1...",
    "kind": "clean-build",
    "repoUrl": "https://github.com/example/repo.git",
    "baseCommit": "a1b2c3d4e5f6...",
    "createdAt": "2026-04-25T10:00:00Z",
    "diskUsageBytes": 524288000,
    "creationDurationMs": 45000
  }
  ```

  Response `400 Bad Request` for invalid `kind` or `dirty` (not supported via REST). Response `500 Internal Server Error` on git or build failures. Response `501 Not Implemented` if no provider is configured.

- `GET /api/v1/starting-points?repo_url=<url>` → list starting points.

  Query parameters:
  - `repo_url` (optional): when present, returns only starting points for that repository. When omitted, returns all starting points across all repositories.

  Response `200 OK`:

  ```json
  {
    "startingPoints": [
      {
        "id": "sp-01HVZ6K9T1...",
        "kind": "clean-build",
        "repoUrl": "https://github.com/example/repo.git",
        "baseCommit": "a1b2c3d4...",
        "createdAt": "2026-04-25T10:00:00Z",
        "diskUsageBytes": 524288000,
        "creationDurationMs": 45000
      }
    ],
    "count": 1
  }
  ```

  Results are sorted newest-first. Response `501 Not Implemented` without a provider.

- `GET /api/v1/starting-points/{id}` → fetch a specific starting point.

  Response `200 OK` matches the per-entry shape from the list endpoint. Response `400 Bad Request` when the id is not found (provider returns "not found"). Response `501 Not Implemented` without a provider.

- `DELETE /api/v1/starting-points/{id}` → reclaim disk by deleting a starting point.

  Response `200 OK`:

  ```json
  { "deleted": "sp-01HVZ6K9T1..." }
  ```

  Response `400 Bad Request` if the id is not found. Response `501 Not Implemented` without a provider.

- `GET /api/v1/starting-points/branch-maintenance/status` — in-flight and
  last-result status of [tracked branch maintenance](../Session-Starting-Points.md#tracked-branch-maintenance).

  Response `200 OK`:

  ```json
  { "configuredTrackedRefs": [], "statuses": [], "count": 0 }
  ```

  `configuredTrackedRefs` are the server's `starting-point.tracked-refs`;
  `statuses` holds one entry per maintained `(project, ref, environment)` that
  has been refreshed. A server that tracks no refs, or runs no maintenance
  service, is in the ordinary unconfigured state and answers `200` with all
  three empty, never an error: the WebUI reads this on every task-details load
  and shows no maintenance badge for it. The refresh triggers
  (`POST .../branch-maintenance/refresh` and `.../webhook`) are different: they
  ask for work, and on a server with no tracked refs they answer `400`.

#### Workspaces

The workspace catalog ([Workspace Repositories → Identity](../Workspace-Repositories.md#identity)). Each workspace has a `ws_<ULID>` identity (`id`), a name unique within its owning team, exactly one owning team (`teamId`; absent for an organization-level workspace, which is what every workspace of a local, single-user server is), and an enrollment (`state`: `none` | `provisional` | `enrolled` | `unenrolled`, the accepted `source` and `revision`, who enrolled and revoked it, and when). The caller's team is its active team, re-verified against live membership; a request without one addresses organization-level workspaces and needs an organization owner or operator. Another team's workspace answers `404`.

- `GET /api/v1/workspaces` → The workspaces of the caller's team (any team member).
- `GET /api/v1/workspaces/{id}` → One workspace of the caller's team; `404` otherwise.
- `POST /api/v1/workspaces` (`CreateWorkspaceRequest { name }`) → `201` with a new, unenrolled workspace owned by the caller's team; the server mints its identity. Needs `ManageTeamResources` (team member). A name the team already uses is `409`.
- `PUT /api/v1/workspaces/{id}/enrollment` (`EnrollWorkspaceRequest { name, source { kind, repository?, path? }, revision? }`) → Enroll the workspace for the caller's team at the given source and full commit revision, registering the identity when the catalog does not have it (an offline enrollment's provisional ID is adopted unchanged; an existing workspace keeps its name). Needs `AdministerWorkspaces` (team administrator); otherwise `403`. An identity another team holds — in this organization or another — is `409` and the message tells the client to enroll a new identity (`ah workspace enroll --new`).
- `DELETE /api/v1/workspaces/{id}/enrollment` → Revoke the enrollment; the workspace, its accepted source and revision (as history), and every task and session that references it remain. Needs `AdministerWorkspaces`. A workspace that is not enrolled is `409`.
- `DELETE /api/v1/workspaces/{id}` → `200` with the deleted `Workspace` as it was. Removes the catalog row; needs `AdministerWorkspaces` (`403` otherwise); another team's workspace is `404`. Every task and session that referenced the workspace keeps its row and names the workspace by identity (`workspace_uid`; a session's integer `workspace_id` reference is released). Once the deletion has committed, the server emits a **workspace-deleted event** (`WorkspaceEvent::Deleted { org_id, team_id, workspace_id }`) to its in-process subscribers, so server state keyed by the workspace (EP5's owned schedules) is retired. The event is best-effort — a subscriber that lags, or another replica, misses it — so such state is also reconciled against the catalog periodically. The integer id is never issued again.
- `GET /api/v1/workspaces/{id}/configuration` → `WorkspaceConfiguration { workspace, fragments: [{ fragmentName, document, enforced }] }`: a workspace of the caller's team and its DB workspace configuration layer, keyed by its identity. `ah` merges the fragments at the DB workspace scope when this server is the one the invoking user named, and records the `workspace` entry as this machine's enrollment record ([Workspaces → Where enrollment state lives](../Workspaces.md#where-enrollment-state-lives)). Any team member; another team's workspace is `404`.
- `GET /api/v1/workspaces/{id}/starting-points` → `NamedStartingPointList { workspaceId, startingPoints: [{ name, originScope, originSource?, definition, valid, refusals: [{ field, reason, message }] }], diagnostics }`: the named starting-point definitions of the workspace's DB workspace layer ([Named Starting Points → Definition](../Named-Starting-Points.md#definition-serves-nsp-req1-nsp-req2-nsp-req5)). `GET .../starting-points/{name}` → one `NamedStartingPoint`. `GET .../starting-points/{name}/resolution` → `NamedStartingPointResolution { workspaceId, name, definitionDigest, cacheKey, descriptor, selected, focus?, cacheMode, trackedRefs, snapshotId }`, planned from the snapshot the server recorded for the enrolled commit (never fetched; `409` when none was recorded, `422` for a refused definition or a selection that does not resolve). Any team member; another team's workspace is `404`.
- `GET /api/v1/workspaces/{id}/org-chart` → `WorkspaceOrgChartResponse { workspaceId, orgName?, templateName?, templateTitle?, autonomyMode, questionAutomation, roles, people, escalationChains, oracles, heartbeats, circuitBreaker, liveSources }`: the workspace's organizational topology, persistent agents, recurring heartbeats and spend circuit-breaker, a deterministic projection of its resolved database configuration (org, team and workspace layers) joined with the scheduler's state for the declared schedules and the spend ledger's measurement of the workspace's circuit breaker and each role's spend this month (`roles[].periodSpend`) ([Workspace Templates → REST API Contract](../Workspace-Templates.md#rest-api-contract-get-apiv1workspacesidorg-chart)). Any team member; another team's workspace is `404`; a resolved configuration that does not validate (a dangling role, an unknown mode, a schedule without a `cron`) is `422`. A workspace with no live state still answers its structure and declared cadences; `liveSources` says which of `scheduledTasks`, `oracleSessions` and `spendLedger` were consulted, and the matching `live` and spend fields are omitted, never zero-filled, when one was not (an unreadable ledger leaves the chart drawn with `spendLedger` false).
- `POST /api/v1/workspaces/{id}/template` (`ApplyWorkspaceTemplateRequest { template, overrides?, connectors?, dryRun? }`) → `ApplyWorkspaceTemplateResponse { dryRun, plan, applied }`: the server-side `ah workspace init --template [--set k=v]… [--with c]… [--dry-run]` for a checkout the server hosts, writing `.agents/workspace.toml`, the template's directories and starter READMEs through the CLI's own planner and merge, and idempotent; `dryRun: true` returns the plan and writes nothing. `plan` and `applied` are the documents `ah workspace init --json` prints (snake_case keys), with `plan.root` `.` and `plan.configuration.path` `.agents/workspace.toml` so no host path leaves the server. The request names no path: the workspace is `{id}` and the server resolves its checkout itself, only when it hosts one whose `.ah-workspace` identity is `{id}` (a single-user server's `workspace_root`). Needs `AdministerWorkspaces` on the workspace's team (for a workspace in a personal profile, its owner or an organization operator); `403` otherwise, `400` for a malformed identity, a blank `template` or an override key that is empty or contains `=`, `404` for a workspace that is not the caller's team's (another team's or organization's is never revealed), `409` when the server does not host the workspace's checkout (always, in a multi-tenant deployment), `422` when the planner refuses the request (unknown template, refused override or connector, pinned key, a symlinked `.agents` / `.agents/workspace.toml` / `.ah-workspace` / template directory, an invalid merged organization), in which case nothing was written. It does not create `.ah-workspace`, enroll the workspace or read a vault. Full rules: [Workspace Templates → Server-Side Template Apply](../Workspace-Templates.md#server-side-template-apply).
- `GET /api/v1/workspaces/{id}/index`, `GET .../issues`, `GET .../issues/{name}`, `GET .../areqs` and `GET .../areqs/{areqId}` → the workspace index, served from the daemon's in-memory index of the checkout the server hosts ([Agentic-Issue-Tracking.md → The Daemon's In-Memory Index](../Agentic-Issue-Tracking.md#the-daemons-in-memory-index); rules: [Workspace-Index.md](../Workspace-Index.md) WSIX-REQ5 and WSIX-REQ6). Any team member; `400` for a malformed identity, `404` for another team's workspace or a missing issue or card, `409` when the server does not host the checkout (always, multi-tenant). Every answer carries `revision` (a digest of the indexed files' paths and stamps) and `computedAt`. `WorkspaceIndexSummary { workspaceId, issues { live, total, byStatus, legacyMarkdown }, requirements { outstanding, total, byStatus, uncarded } }`; `WorkspaceIssueList { items: [WorkspaceIssue { name, path, title, status, statusText, recorded, observedIn, area }], truncated }`, newest recorded first; `WorkspaceIssueDetail` adds `text` (the org source, up to 256 KiB) and `truncated`; `WorkspaceAreqList { items: [WorkspaceAreq { id, title, specPath, line, status, statusTag, outstanding, text, milestones: [{ file, id, title, status }] }], truncated }`, in id order; `WorkspaceAreqDetail` adds `section { heading, startLine, text, truncated }`. Issue `status` is `filed`, `provisional`, `open`, `in_progress` or `nonconforming`; requirement `status` is `proposed`, `approved`, `planned`, `implemented`, `rejected`, `superseded` or `withdrawn` (`ah_rest_api_contract::workspace_index`).
- `POST /api/v1/workspaces/prepare` → Prepare a writable workspace on this REST server's executor side. The request/response bodies reuse `ah_core::workspace_prep` (`repoPath`, `startingPoint`, `workingCopyMode`, optional `fsSnapshots`, optional `taskId`) and return a prepared workspace with a remote host handle.
- `POST /api/v1/workspaces/cleanup` → Clean up a workspace prepared by the REST endpoint using its cleanup token and execution path.

#### Workspace Delta Application

- `POST /api/v1/delta/apply`

Applies an `ah-workspace-delta` payload inside the target environment. The
request body contains `workspacePath` and `delta`; the target workspace must be a
valid VCS repository checked out at the delta's ancestor commit. Response fields
include `success`, `layersApplied`, `untrackedFilesWritten`,
`binaryFilesWritten`, optional `error`, and optional `conflictLayer`.

**Who may apply, and where.** ☐ Proposed (2026-12-10; security fix for
the audit's delta/apply finding: before it, any tenant of a hosted server
could write into any checkout the server could write).
The route writes a host path the caller names, so it is a route of a server
that hosts its owner's checkouts (a single-user daemon, or the REST access
point of a container or VM that the owner launched), never a tenant-facing one:

- **Multi-tenant and hosted deployments do not serve it.** The route is not
  mounted: a caller the server authenticates gets `404`, and one it does not
  gets the authentication refusal (`401`, or `403` for a local daemon
  credential). The handler refuses a multi-tenant server `403` if it is ever
  reached anyway, as the other host-filesystem routes are refused. Nothing is
  written either way.
- **On a single-user server it needs the owner's REST credential** (`ApiKey`
  or `Bearer`, validated by the tenant middleware), and only when REST
  authentication is configured; a server without REST authentication cannot
  verify one and refuses every request `401`, as it does on the data
  endpoints. A session capability token, a UI credential and an SDK token are
  refused `403`: an agent session must not write into the owner's checkouts.
  No credential, or an unknown scheme, is `401`.
- **The target is confined to the owner's workspace roots**: the server's
  `workspace_root` and each `execution.allowed_workspace_prefixes` entry. A
  server with none configured refuses every request `403`. The server
  canonicalizes the roots and `workspacePath` (resolving `..` and every
  symbolic link) and requires the canonical path to lie inside a canonical root,
  by path component. It then requires the root of the repository it opens
  there, and that repository's git directory (a symbolic-linked `.git`, a
  linked worktree's or a submodule's `gitdir`, and a worktree's `commondir`),
  to lie inside the same roots, so neither an enclosing repository nor git
  metadata elsewhere is written. It writes through the canonical path. A path
  outside every root, including one that leaves a root through a symbolic link,
  is `403`, and nothing is written. A delta entry inside `.git` (any case) is
  `400`: the delta never writes the repository's metadata.
- The confinement is checked once, before the writes; a local process that can
  rename directories inside a root between the check and the writes is not
  defended against. The roots are the owner's own directories.

The host's client (`ah_workspace_delta::apply_delta_remote`) therefore needs
the environment's owner credential, and the environment's server needs a
workspace root that covers its checkout.

#### Draft Task Management

Drafts allow users to save incomplete task configurations for later completion and persistence across browser sessions.

Drafts are durable, org-scoped records, each owned by a team or by its creator's
personal profile; who sees one, and what a list returns, is
[Organizations and Teams → Resource Ownership](../Organizations-and-Teams.md#resource-ownership). An
empty prompt and an empty `agents` array are valid because the form is
intentionally incomplete; task-launch validation happens only when the draft
is launched.

- `POST /api/v1/drafts` → Create a new draft task

  Request:

  ```json
  {
    "prompt": "Implement user authentication...",
    "repo": { "mode": "none" },
    "agents": [],
    "runtime": {
      "type": "local"
    },
    "delivery": {
      "mode": "patch"
    }
  }
  ```

  Response `200 OK`:

  ```json
  {
    "id": "0198e96a-6b4d-7a31-a091-c565868f8e39",
    "prompt": "Implement user authentication...",
    "repo": { "mode": "none" },
    "agents": [],
    "runtime": { "type": "local" },
    "delivery": { "mode": "patch" },
    "createdAt": "2026-08-25T09:00:00.000000Z",
    "updatedAt": "2026-08-25T09:00:00.000000Z"
  }
  ```

  `repo.mode = "git"` requires a parseable non-empty `repo.url`.
  `repo.mode = "none"` requires `url` and `branch` to be omitted. Draft
  repository objects do not accept the task-creation-only `commit` field;
  likewise draft runtime and delivery objects contain only `type` and `mode`,
  respectively, matching the JavaScript `DraftCreate` contract exactly.

- `GET /api/v1/drafts` → List user's draft tasks

  Response `200 OK`:

  ```json
  {
    "items": [
      {
        "id": "0198e96a-6b4d-7a31-a091-c565868f8e39",
        "prompt": "Implement user authentication...",
        "repo": { "mode": "none" },
        "agents": [],
        "runtime": { "type": "local" },
        "delivery": { "mode": "patch" },
        "createdAt": "2026-08-25T09:00:00.000000Z",
        "updatedAt": "2026-08-25T09:00:00.000000Z"
      }
    ]
  }
  ```

- `PUT /api/v1/drafts/{id}` → Atomically apply a partial draft update and
  return the complete updated draft. `createdAt` is immutable.

- `DELETE /api/v1/drafts/{id}` → Delete a draft task and return `204 No Content`.

- `GET /api/v1/drafts/{id}` → Get the complete persisted draft task.

Get, update, and delete return `404 Not Found` when the draft is absent or
outside the caller's org/team visibility scope. Malformed persisted payloads
fail closed with a server error; they are never projected as empty-agent drafts.

- Optional helper endpoints used by CLI completions and WebUI forms:
  - `GET /api/v1/projects` → List known projects per tenant for filtering.
  - `GET /api/v1/repos?tenantId=<id>&projectId=<id>` → Returns repositories the service has indexed (from historical tasks or explicit imports). Each item includes `id`, `displayName`, `scmProvider`, `remoteUrl`, `defaultBranch`, and `lastUsedAt`, mirroring common REST patterns for repository catalogs.
  - `GET /api/v1/repositories/{id}/branches` → List branches for a specific repository. Returns branch information including names, default branch status, and last commit info.
  - `GET /api/v1/repositories/{id}/files` → List files tracked by VCS for a specific repository. Returns file paths and metadata.
  - `GET /api/v1/repositories/{id}/autocomplete?q=<query>&types=<types>&limit=<n>` → Autocomplete for files, workflows, workspace terms, absolute paths, and shell commands of one repository.
  - `GET /api/v1/autocomplete?trigger=&needle=&mode=&repository_id=|session_id=|workspace_id=` → The composers' completion by mode ([Composer Autocomplete](#composer-autocomplete)).
  - `GET /api/v1/prompt-history` → The caller's earlier prompts where a composer sends ([Prompt History](#prompt-history)).
  - `GET /api/v1/workspaces` → The workspace catalog of the caller's team (see [Workspaces](#workspaces)).
  - `GET /api/v1/workspaces/{id}` → One catalog workspace with its enrollment.

CLI parity:

```
ah remote repos [--tenant <id>] [--project <id>] [--json]
ah workspace list [--format json] [--remote-server <URL>]
ah workspace show [PATH] [--remote-server <URL>]
```

The `ah remote` subcommands call the endpoints above and surface consistent column layouts (name, provider, branch for repos). The workspace catalog is reached through `ah workspace` ([CLI → workspace](../CLI/workspace.md)): `list` prints identity, name, enrollment state and team, and `--format json` prints the catalog entries.

#### Followers and Multi‑OS Execution

- `GET /api/v1/sessions/{id}/info` → Session summary including current fleet membership (server view), health, and endpoints.

Notes:

- Sync‑fence and followers run are leader‑executed actions over SSH. They are not exposed as server‑triggered REST methods. The server observes progress via QUIC control‑plane events and rebroadcasts them on the session SSE stream.

#### Onboarding Workflow

The first-run onboarding flow lives under `/api/onboard/*` (note: **outside** the `/api/v1` namespace). The server drives a one-time setup wizard that detects installed multiplexers and agents, helps the user install the AH daemon and CLI symlink on macOS, imports credentials from existing browser sessions, and persists the resulting configuration. Aside from `GET /api/onboard/status`, every endpoint is platform- and state-dependent — handlers may legitimately return `501 Not Implemented` on unsupported platforms (e.g., macOS-specific daemon setup on Linux).

- `GET /api/onboard/status` → return the full system state needed by the wizard.

  Response `200 OK`:

  ```json
  {
    "onboardingCompleted": false,
    "platform": "darwin",
    "daemon": {
      "installed": true,
      "running": true,
      "plistPath": "~/Library/LaunchAgents/com.agentharbor.daemon.plist",
      "socketPath": "~/.agent-harbor/daemon.sock"
    },
    "cliSymlink": {
      "exists": true,
      "path": "/usr/local/bin/ah",
      "target": "/Applications/Agent Harbor.app/Contents/Resources/ah"
    },
    "fskitExtension": {
      "activated": true,
      "bundleId": "com.agentharbor.fskit"
    },
    "multiplexers": [{ "name": "tmux", "path": "/opt/homebrew/bin/tmux", "version": "3.4" }],
    "agents": [
      {
        "name": "claude-code",
        "installed": true,
        "authenticated": true,
        "configPath": "~/.claude/config.json"
      }
    ],
    "currentConfig": {
      "multiplexer": "tmux",
      "agents": ["claude-code"]
    }
  }
  ```

  `daemon`, `cliSymlink`, and `fskitExtension` are `null` on non-macOS platforms. `currentConfig` is `null` until the user has completed `POST /api/onboard/select-tools` at least once.

  > ☐ Proposed 2026-12-21: `GET /api/onboard/status` also returns `session_import` (`{ "enabled": true, "agents": [...], "supported_agents": [{ "id": "claude-code", "display_name": "Claude Code" }, ...] }`) exposing the server's canonical `SessionFileAgent` catalog and persisted `[onboarding.session_import]` preference so onboarding clients hydrate their Advanced Settings session-import tree directly from the backend registry (`specs/User-Onboarding.md` ONB-ADV-2).

- `POST /api/onboard/system-setup` → install the daemon and create the CLI symlink (macOS only).

  Request:

  ```json
  { "installDaemon": true, "createCliSymlink": true }
  ```

  Response `200 OK`:

  ```json
  { "daemonInstalled": true, "cliSymlinkCreated": true, "errors": [] }
  ```

  > **Status: Stub.** The handler currently returns a placeholder response with `errors: ["System setup not yet implemented"]`. Wire-up is pending. Response `501 Not Implemented` on non-macOS platforms.

- `POST /api/onboard/select-tools` → persist the user's multiplexer and agent selections to the config file.

  Request:

  ```json
  { "multiplexer": "tmux", "agents": ["claude-code", "codex"] }
  ```

  Response `200 OK`:

  ```json
  { "success": true, "configPath": "~/.config/agent-harbor/config.toml" }
  ```

  Response `400 Bad Request` if `agents` is empty.

- `POST /api/onboard/import-credentials` → import login state for an AI service from a browser profile.

  Request:

  ```json
  { "agent": "claude", "accountName": "user@example.com" }
  ```

  Response `200 OK`:

  ```json
  { "success": false, "importedFrom": null }
  ```

  > **Status: Stub.** The handler currently returns hardcoded `success: false`. Real credential import via `ah-credentials` is pending.

- `GET /api/onboard/browser-profiles` → discover browser profiles with active AI service sessions.

  Response `200 OK`:

  ```json
  {
    "profiles": [
      {
        "browserName": "Google Chrome",
        "profileName": "Default",
        "profilePath": "~/Library/Application Support/Google/Chrome/Default",
        "services": [
          { "service": "ChatGPT", "hasCookies": true },
          { "service": "Claude", "hasCookies": true }
        ]
      }
    ]
  }
  ```

  Only profiles with cookies for at least one supported AI service (ChatGPT, Claude, Gemini, Grok) are returned.

- `POST /api/onboard/migrate-cookies` → copy AI-service cookies from one or more source browser profiles into AH's own cookie jar.

  Request:

  ```json
  {
    "profilePaths": ["~/Library/Application Support/Google/Chrome/Default"]
  }
  ```

  Response `200 OK`:

  ```json
  {
    "results": [
      {
        "source": "~/Library/Application Support/Google/Chrome/Default",
        "cookiesWritten": 47,
        "cookiesSkipped": 3,
        "warnings": []
      }
    ]
  }
  ```

  Individual per-profile failures surface as entries in `warnings`; the endpoint itself does not error out. `cookiesSkipped` counts cookies that already existed in the AH cookie jar.

- `POST /api/onboard/complete` → mark onboarding as completed in config, persist third-party session import preferences, and trigger local third-party session import when enabled.

  > ☐ Proposed 2026-12-21: Accepts an optional JSON body `{ "session_import": { "enabled": true, "agents": ["claude-code", "codex", ...] } }` (omitting the body or `session_import` defaults to `"Import all"` for backwards compatibility; unknown agent IDs return `400 Bad Request`). Persists `[onboarding.session_import]` to `config.toml` and, on single-user local servers when `enabled` is `true` with a non-empty agent list, triggers `session_import_upload` filtered to `agents` and returns a `session_import` summary (`specs/User-Onboarding.md` ONB-ADV-5). Imported sessions are copied as-is (only git remote URLs are redacted), so tool outputs and environment dumps carrying secrets ARE imported.

  Request (optional; omitting body or `session_import` defaults to `"Import all"`):

  ```json
  {
    "session_import": {
      "enabled": true,
      "agents": ["claude-code", "codex"]
    }
  }
  ```

  Response `200 OK`:

  ```json
  {
    "success": true,
    "onboarding_completed_at": "2026-12-21T12:00:00Z",
    "session_import": {
      "enabled": true,
      "triggered": true,
      "in_progress": false,
      "imported": 2,
      "skipped": 0,
      "failed": 0,
      "agents": ["claude-code", "codex"]
    }
  }
  ```

- `POST /api/onboard/enable-fskit` → request user approval to activate the AgentHarborFS FSKit extension (macOS only).

  Response `200 OK`:

  ```json
  {
    "success": true,
    "newlyEnabled": true,
    "activated": true,
    "error": null
  }
  ```

  - `newlyEnabled`: `true` if this call triggered the activation flow; `false` if it was already active.
  - `activated`: post-call state of the extension.
  - `error`: present on failure (`success: false`); the previous OSSystemExtensionManager flow required admin privileges, the new path does not.

#### Extensions

Manage [Extensions](../Extensions.md) — the unified add-on unit bundling agent-affecting
pieces (skills / MCP servers / credentials / agent plugins) and workspace UI
surfaces (`[[ui_plugins]]`). Enablement and per-extension options are ordinary
configuration — the `extensions.<name>.enabled` and `extensions.<name>.options.<key>` keys
of the `extensions` config fragment across the `tenant` | `team` | `workspace` |
`repo` scopes, merged by the general configuration engine (grants enforced by the
fragment's `enforced` pins). This surface edits those fragment keys and is the
REST projection the CLI, WebUI, and Marketplace share; it aligns with how the
reform edits fragments. Disabled/remediation state is configuration too — the
`extensions.<name>.disabled` / `extensions.<name>.disabled-reason` /
`extensions.<name>.remediation` (inline message string) / `extensions.<name>.remediation-file`
(file reference) keys of the same `extensions` fragment (set and pinned
by an admin removal), surfaced here from the merged configuration.

- `GET /api/v1/extensions` → list the offered Extensions and their enablement state for
  the caller's effective scopes.

  Response `200 OK`:

  ```json
  {
    "extensions": [
      {
        "name": "repo-stats",
        "title": "Repository Stats",
        "version": "1.0.0",
        "description": "Per-repo throughput, review latency, and CI health.",
        "affectsSessions": true,
        "state": "enabled",
        "scopes": ["tenant", "repo"],
        "options": { "project": "storefront", "window": "30d" }
      },
      {
        "name": "old-metrics",
        "title": "Old Metrics",
        "affectsSessions": false,
        "state": "disabled",
        "disabledReason": "Removed from the offered catalog on 2026-07-20.",
        "remediation": "Navigate to https://example.com/extensions/repo-stats to install the replacement Extension.",
        "remediationFile": "ah-db://acme/old-metrics"
      }
    ]
  }
  ```

  - `state` is `enabled`, `disabled`, or `available` (offered, enabled
    nowhere). A `disabled` entry carries
    `disabledReason` plus the remediation pair — an inline `remediation` message
    string and/or a `remediationFile` file reference (an `ah-db://$org|$team/<name>`
    virtual file, an `ah-lib://<path>` asset, or a repo-relative path). The disabled
    card / `ah extensions info` renders the `remediationFile` markdown when set, else the
    inline `remediation` string; the entry is never silently omitted.
  - `affectsSessions` is the derived classification: session-affecting Extensions
    are selectable per-task and per-role; a `[[ui_plugins]]`-only Extension
    (`affectsSessions: false`) resolves per-`(tenant, workspace)` and is
    always-on for that workspace's surfaces.

  - `scopes` names the scopes whose `extensions` fragment enables the
    Extension for the caller (`tenant`, `team`), and `host` when the server's
    own configuration does.
  - The listing names every Extension the server offers (its installed store
    and the built-ins) and every one the organization's configuration names.
    The response also carries the server's own effective `default` set,
    `installed` store and `clamped` diagnostics. Any authenticated caller.

- `GET /api/v1/extensions?category=workspace-template` → the installed and
  built-in Workspace Templates ([Workspace Templates](../Workspace-Templates.md)),
  for the WebUI New Workspace template picker. Any authenticated caller.
  Response `200 OK`, `WorkspaceTemplateCatalogResponse`:

  ```json
  {
    "extensions": [
      {
        "name": "solo-full-company",
        "title": "Solo Full-Company Operating System",
        "version": "1.0.0",
        "description": "One human owning Engineering, Marketing, Finance, and Legal through async textual artifacts.",
        "categories": ["workspace-template"],
        "source": "built-in",
        "autonomyMode": "department-owner",
        "enabledPractices": ["spec-driven-development", "workspace-coordinator"],
        "recommendedConnectors": ["stripe-finance"],
        "options": [
          { "key": "monthly_spend_cap_usd", "type": "int", "default": "2500", "required": false }
        ],
        "directories": [{ "path": "specs", "hasReadme": true }],
        "roles": [
          {
            "id": "finance_lead",
            "grants": ["spend.approve"],
            "monthlySpendUsd": "${options.monthly_spend_cap_usd}"
          }
        ],
        "escalation": [{ "category": "spend.approve", "roles": ["finance_lead", "founder_owner"] }],
        "schedules": [
          {
            "id": "daily-cross-department-briefing",
            "cron": "${options.daily_briefing_cron}",
            "target": "@coordinator"
          }
        ],
        "triggers": []
      }
    ],
    "problems": []
  }
  ```

  The entries are the same Extensions `ah workspace templates list` reports
  (an installed Extension shadows a built-in of its name). Manifest strings are
  returned as written: a `${options.<key>}` reference is not substituted, so a
  client can preview an override. `problems` has one line per Extension whose
  manifest could not be read; it is never silently dropped. A missing
  `category`, or a category other than `workspace-template`, `saas-connector`
  and `department-preset` (below), is `400`. The endpoint reads; it applies
  nothing.

- `GET /api/v1/extensions?category=saas-connector` and
  `GET /api/v1/extensions?category=department-preset` → the installed and
  built-in [Department SaaS Connectors](../Department-SaaS-Connectors.md) and
  Department Presets, for the WebUI Marketplace **Department Connectors** tab.
  Any authenticated caller. (M6, agent-proposed, pending human approval.)
  Response `200 OK`, `ConnectorCatalogResponse`:

  ```json
  {
    "extensions": [
      {
        "name": "stripe-finance",
        "title": "Stripe Finance & Billing Connector",
        "version": "1.0.0",
        "description": "Read-only Stripe ledger, payouts, invoices, …",
        "categories": ["saas-connector"],
        "source": "built-in",
        "dependsOn": [],
        "connectorPolicy": {
          "department": "finance",
          "allowedEgressHosts": ["api.stripe.com", "files.stripe.com"],
          "shieldPatterns": ["stripe_live_key", "crm_contact_pii"],
          "readOnlyTools": ["stripe.balance.get", "stripe.invoices.list"],
          "writeGatedTools": [
            {
              "tool": "stripe.refunds.create",
              "approvalCategory": "spend.approve",
              "amountField": "$.amount_usd",
              "artifactDir": "departments/finance/outbox/refunds"
            }
          ],
          "forbiddenTools": ["stripe.payouts.create"]
        },
        "accessMode": {
          "default": "write-gated",
          "option": "access_mode",
          "values": ["read-only", "write-gated"]
        }
      }
    ],
    "problems": []
  }
  ```

  The entries are the Extensions of that category in the layered store
  `--with` resolves through (an installed Extension shadows a built-in of its
  name), sorted by name. `connectorPolicy` is the manifest's
  `[connector_policy]` as written; it is present for a `saas-connector` and
  absent for a `department-preset`, whose members are its `dependsOn`, in
  declaration order. `accessMode` is the `--mode` argument of the manifest's
  first `ah-mcp-connector` server: a literal argument is a fixed mode
  (`values` is that one mode, no `option`); an argument that is exactly
  `${options.<key>}` is selectable, with `option` the key, `default` that
  option's default (absent when it has none) and `values` its `enum` values.
  It is absent when no `ah-mcp-connector` server takes a `--mode` argument
  (another server's `--mode` is not read as an access mode). It is the mode
  a launch uses when no option value overrides it, not the effective value at
  any scope. `credentials` and `executorCredentials` (connectors only, each
  omitted when empty) are the manifest's `[[credentials]]` and
  `[[executor_credentials]]` as written, in manifest order, for the WebUI's
  **Configure Credentials** wizard: `name`, `service`, `kind`, `scopes`, and
  `addCommand`, the `ah credentials add` command that seals the credential,
  the same text the `ah workspace init --with` setup hint prints (M6,
  operator decision H; this wording agent-proposed, pending human approval):

  ```json
  "executorCredentials": [
    {
      "name": "qbo-write-oauth",
      "service": "quickbooks",
      "kind": "oauth_subscription",
      "scopes": ["com.intuit.quickbooks.accounting"],
      "addCommand": "ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>"
    }
  ]
  ```

  They are declarations, never a credential's state, and hold no secret:
  whether a connector's credentials are sealed, expired or missing is the
  credential status below, read one Extension at a time.
  `problems` is as for the template listing. The endpoint reads; it applies
  nothing.

- `GET /api/v1/extensions/{name}/credential-status` → the state of each
  credential the Extension's manifest declares, the session's
  (`[[credentials]]`) and the approved-call executor's
  (`[[executor_credentials]]`), in the daemon's device vault, for the vault
  credential health badges of the WebUI **Department Connectors** tab. (M6,
  operator decision R, approved 2026-11-15; the executor credentials and
  `role` by the operator's ruling on M4's QuickBooks credential-card
  question, approved 2026-11-23 by operator (relayed by fm-mgr); this wording
  agent-proposed, pending human approval.) Any authenticated caller, as for
  the catalog. Response `200 OK`, `ExtensionCredentialStatusResponse`:

  ```json
  {
    "name": "stripe-finance",
    "vault": "readable",
    "credentials": [
      {
        "name": "stripe-restricted-key",
        "role": "session",
        "kind": "api_key",
        "state": "sealed",
        "service": "stripe",
        "intersectedHosts": ["api.stripe.com"]
      },
      { "name": "stripe-write-key", "role": "executor", "kind": "api_key", "state": "missing" }
    ]
  }
  ```

  An OAuth bundle's entry also carries `oauth`, e.g.
  `"oauth": { "expiresAt": 1794916800, "expired": false, "refreshTokenStored": true }`.
  - **It never returns a secret.** No access token, refresh token, API key,
    bearer token or OAuth client secret is part of the response, nor anything
    derived from one; only the facts listed here are. The vault is read with
    the passphrase or OS keystore the daemon's other vault stores use
    (`AH_VAULT_PASSPHRASE`, `AH_VAULT_PASSPHRASE_FILE`, else the OS keystore)
    and locked again before the answer is built.
  - **Which Extension.** `{name}` resolves in the same layered store as the
    catalog and `--with` (an installed Extension shadows a built-in of its
    name). A name that is not an Extension name (empty, longer than 128
    bytes, or holding anything but ASCII letters, digits, `.`, `_` and `-`,
    or starting with `.`) is `400`; a name no Extension has is `404`; an
    installed Extension whose manifest cannot be read is `422`, with the
    reason.
  - **Which vault entry.** A declared credential is matched as a launch
    matches it. When the manifest declares its `service` (operator decision
    H, approved 2026-11-19; every `saas-connector` credential declares one;
    this bullet, Department SaaS Connectors M7c text, approved 2026-11-21 by
    operator, relayed by fm-mgr),
    the match is the vault service credential whose sealed `name` and
    `service` both equal the declared ones; an entry of that name under
    another service is not a match. When it declares none, the match is
    every entry whose sealed `name` equals the declared `name`, whatever its
    service. `state` is `sealed` for exactly one match, `missing` for none and
    `ambiguous` for several (a launch refuses both); it is `unknown` when
    `vault` is not `readable`. `service` is the matched entry's vault
    service, present only when `sealed`.
  - **`role`** says who uses the credential: `session` for a
    `[[credentials]]` entry, which a launch gives the agent's session as a
    placeholder, and `executor` for an `[[executor_credentials]]` entry,
    which only the executor of an approved call binds
    ([Department-SaaS-Connectors.md → Extension Manifest Schema](../Department-SaaS-Connectors.md#extension-manifest-schema-connector_policy--trigger_adapters),
    "The executor's write credential"). The list holds every session
    credential in manifest order and then every executor credential in
    manifest order; the manifest validation rules keep the two roles' names
    apart, so `name` and `role` together name one declaration. A connector
    that declares only executor credentials (`quickbooks-accounting`) is
    therefore listed with them, not as declaring nothing. An executor
    credential is matched to its vault entry by the rule above, as the
    approved-call executor binds it, and every other field means the same
    for both roles; `intersectedHosts` is computed by the
    rule the executor's broker binds with, against the same manifest list.
  - **Versioning.** This document states no versioning policy beyond the
    one version in the path (`/api/v1`, under
    [API Conventions](#api-conventions)), and `info.version` of the
    generated OpenAPI document is the server build's package version, not a
    contract version. Within `v1`, earlier changes were made additively: a
    new field that one side may lack, with the reading of its absence
    stated beside it (the daemon registration's `daemonVersion`, "a daemon
    from before that decision sends none of them"). `role` follows that
    practice: the server always sends it, and a client accepts its absence.
    A server from before it sends no `role` and lists session credentials
    only, so a client reads an entry without
    `role` as `session`, and a declared executor credential missing from
    such an answer as not reported by that server rather than as missing.
    A client from before it ignores the field (no contract type here
    refuses unknown fields), and reads the executor entries as further
    declared credentials, which its badge rules treat like session ones.
  - **`oauth`** is present when the matched entry is an OAuth bundle (the
    sealed `oauth` object, [Department-SaaS-Connectors.md → Vault Sealing &
    OAuth2 Flows](../Department-SaaS-Connectors.md#vault-sealing--oauth2-flows-ah-credentials)):
    `expiresAt` is the access token's expiry in Unix seconds (absent when the
    bundle records none), `expired` is true when `expiresAt` is at or before
    the server's clock, and `refreshTokenStored` says whether a refresh token
    is sealed beside it (whether, not which).
  - **`intersectedHosts`** is present for a sealed credential of a
    `saas-connector`: the hosts the egress broker would release it to,
    computed by the broker's own rule — the hosts both the sealed list (the
    bundle's `oauth.allowed_egress_hosts`, or a static credential's
    `allowed_egress_hosts`) and the manifest's `[connector_policy]
allowed_egress_hosts` name, in the sealed list's order; a static
    credential sealed with no list takes the manifest's. An empty list means
    the broker would bind the credential to no host.
  - **`vault`** is `readable`; `absent` when no vault is enrolled on the
    daemon's device (every credential is then `missing`); `locked` when the
    daemon cannot unlock it; `unreadable` when a sealed service credential
    does not open or parse, or is another one than its object id says. For `locked`
    and `unreadable`, `vaultProblem` says why, never with a secret. The
    vault is not read for an Extension that declares no credentials of
    either role (`credentials` is empty and `vault` is `readable`).
  - **Freshness.** Unlocking is a deliberately slow key derivation, and the
    WebUI asks once per connector, so the server keeps the secret-free facts
    of one vault read for up to 15 seconds and every request in that window
    is answered from them; a credential sealed or removed meanwhile shows on
    the next read.
  - **Scope.** The vault is the daemon operator's own, as are the credentials
    a single-user launch injects. A multi-tenant server answers `404`, as
    does a server that keeps no device vault (no credential registry).
  - The endpoint reads; it changes nothing in the vault or the configuration.
    Which badge a client shows is the client's: see
    [Department-SaaS-Connectors.md → WebUI Surface](../Department-SaaS-Connectors.md#webui-surface).

- `GET /api/v1/extensions/{name}` → the Extension's full manifest projection: `title`,
  `readme`, `skills`, `mcpServers`, `plugins`, `uiPlugins`, required
  `credentials` (with scopes), the `[[options]]` schema, declared capabilities,
  `affectsSessions`, `supersededBy`, and — when disabled — `remediation` /
  `remediationFile`. This
  is the schema the settings/launch **options dialogs** render as the product's
  first schema-driven form.

  The `options` schema entries carry `key`, `type` (`string` | `bool` | `int` |
  `enum` | `secret-ref`), `label`, `description`, `default`, `enum` (for the enum
  type), and `required`.

- `PUT /api/v1/extensions/{name}/options?scope=<tenant|team|workspace|repo>` → set the
  per-extension option values at a scope, writing the `extensions.{name}.options.<key>`
  keys into the `extensions` fragment at that scope. A `secret-ref` option value names
  a vault credential rather than a plaintext value.

  Request:

  ```json
  { "options": { "project": "storefront", "window": "90d" } }
  ```

  ☐ For a plugin's declared options (2026-12-17, PMON-M8;
  [Plugin-Framework § Publishing options to a server](../Plugin-Framework.md#publishing-options-to-a-server)),
  `scope=tenant` only (another scope: `400 scope-unsupported`). Organization
  owner or operator only (`403` otherwise), with a user login. Each value is validated against the
  manifest (its type, and a `json` option's `schema`). A failing value is
  refused `400` with `{ "key", "error" }`, and nothing is written. On success
  the running plugin host gets `plugin/options` at once. Response:
  `200 { "options": { … the tenant's stored values … } }`.

- `GET /api/v1/extensions/defaults?scope=<tenant|team|workspace|repo>[&workspaceId=…|&repoId=…]`
  and `PUT /api/v1/extensions/defaults` → read and edit the per-scope enabled set. A
  `PUT` sets or clears the `extensions.{name}.enabled` keys in the scope's `extensions`
  fragment and may carry option overrides:

  ```json
  {
    "scope": "repo",
    "repoId": 42,
    "add": [{ "name": "figma-wireframing" }],
    "remove": ["legacy-linter"]
  }
  ```

  Repo-scope defaults propagate to every workspace that includes the repo; the
  effective default for a task is `UNION(tenant, workspace, repo)`.
  `workspaceId` is the workspace's `ws_<ULID>` catalog identity and must name a
  workspace of the caller's team (`404` otherwise): the DB workspace scope is
  keyed by identity, never by the catalog's internal integer id.

- `POST /api/v1/extensions/install/plan` → what installing an Extension would
  request, without installing it. Body `{ "name": "<name>[@<version>]",
"marketplace": "<registry root>" }`. The artifact is fetched from the signed
  registry and verified first (`400` when it does not verify). Response `200`:
  the `extension`, `version`, `revision` (content hash) and signing `publisher`,
  and `parts`, one per capability-bearing part: `partType`, `partId`, for a
  `ui-plugin` part its `pluginId` (the `ah-plugin.json` id the plugin host runs
  it under), `requested` and `required` (each a list of `{ name, scope }`
  capability accesses, a UI plugin's intent forms among them).

- `POST /api/v1/extensions/install` → install an Extension for the caller's
  organization through the one install path. Organization owner or operator
  only (`403` otherwise). Body: `name`, `marketplace`, `approvals` (one
  `{ partType, partId, approved: [{ name, scope }] }` per part; anything a part
  requests and its approval does not list is denied, and a part not listed is
  denied whole) and `scope` (`user` default, `repo`, `repo-user`: the
  `[extensions] default` set the Extension joins), and `updatePolicy`
  (`only-manual-update`, the default, `auto-update-only-with-the-same-capabilities`
  or `auto-update-always`: the organization's package update policy for it).
  The verified artifact is
  installed by the EX18 transaction into the organization's owner grants record
  ([Extensions](../Extensions.md) § Capability-bearing parts and grants), with
  the organization's `extensions` configuration fragment as the administrator
  ceiling; each `[[ui_plugins]]` part is staged into the plugin host under its
  `ah-plugin.json` id and the host reloads. Response `200`: `extension`,
  `version`, `revision`, `publisher`, `parts` (each part's `state`: `granted`,
  `grant-blocked` with its `missingRequired`, or `not-selected`),
  `stagedPlugins`, `default` and `floorWarning`. `400` for an artifact that does
  not verify, is not signed by an authenticated publisher account, or fails an
  activation check; `409` when another installed Extension already runs a plugin
  under one of its plugin ids, or the record moved underneath the install.

- `POST /api/v1/extensions/update` → update an installed Extension under its
  update policies ([Extensions](../Extensions.md) § Per-plugin update
  authorization). Organization owner or operator only. Body `{ "name":
"<name>[@<version>]", "marketplace": "<registry root>" }`. A candidate the
  policies permit installs with the approvals carried to its revision (under
  `auto-update-always`, everything its plugins request, within the
  administrator's ceiling): `outcome: "installed"` with the `parts` and
  `stagedPlugins`. A candidate they refuse, such as one whose plugin asks for
  a new intent form under `only-manual-update` or
  `auto-update-only-with-the-same-capabilities`, changes nothing and is
  `outcome: "pending"` with the `detail` naming what blocks it, until an
  install of it with approvals approves it. `outcome: "current"` when it is
  installed already.

  ☐ On a server whose plugins directory is read-only, or that runs its plugin
  host as a separate service (socket mode; the fleet hub), an install or an
  update that would stage or replace a `[[ui_plugins]]` part is refused `409`
  with `code: "plugins-dir-read-only"` and the directory, and nothing is
  written. Such a server's automatic update pass skips such an Extension
  ([Plugin-Framework § The packaged plugin host](../Plugin-Framework.md#the-packaged-plugin-host)).

- `GET /api/v1/extensions/{name}/grants` → the installed Extension's parts in
  the caller's organization: for each, `partType`, `partId`, `pluginId`,
  `requested` and `required` (intent forms included), `approved`, `state`,
  `effective` and `missingRequired`. `404` when the organization has not
  installed it.

- `PUT /api/v1/extensions/{name}/grants` → approve, narrow or deny parts.
  Organization owner or operator only. Body `{ "approvals": [{ partType,
partId, approved }] }`: each listed part's approval becomes exactly its
  `approved` set (an empty set denies it); parts not listed keep theirs. The
  parts' recorded states are re-resolved in the same write, so the next use
  sees the change. Response: the grants, as `GET` returns them.

- ☐ Setup ([Extensions.md → The setup plan and its operations](../Extensions.md#the-setup-plan-and-its-operations)). _Approved 2026-12-16 by ZK (VA-I4 setup plan and operations, with the failure rule)._
  - `POST /api/v1/extensions/{name}/setup/plans` → the setup session submits its plan,
    `{ "operations": [...] }`; `201 { planId, planHash, approvalRequestId }`, or `422` naming
    the first operation a setup may not make.
  - `POST /api/v1/extensions/{name}/setup/plans/{planId}/apply` → apply the next operation,
    `{ "operation": {...} }`; `200` with its record. `409` until the plan is approved, and for
    any operation other than the plan's next unapplied one. An operation that fails answers
    `422` with the revert's result: the plan stops and the applied operations are reverted.
  - `GET /api/v1/extensions/{name}/setup` → the current plan, its decision and each
    operation's record.
  - Removing or disabling the Extension reverts the records; its response lists the operations
    left because their target changed since.

- `POST /api/v1/extensions/{name}/grants/revoke` → revoke one grant.
  Organization owner or operator only. Body `{ partType, partId, access }`:
  the access leaves the part's approval and the next use of it is refused.
  Response: the grants, as `GET` returns them.

- `POST /api/v1/extensions/uninstall` → remove an Extension from the caller's
  organization. Organization owner or operator only. Body `{ "name": "<name>" }`.
  Its install record, approvals and part states leave the owner grants record;
  once no organization has it installed, its plugins leave the plugin host.
  Response `200` `{ extension, removed }`.

- `POST /api/v1/extensions` (add-from-file) and `POST
/api/v1/extensions/publish` (gated by `publication.approve`) — add an unsigned
  local Extension to a scope's default set and publish one outward, as
  specified in EX5/EX6. An add-from-file records no approvals and stages no UI
  plugin: only an install through `POST /api/v1/extensions/install` does.
  `DELETE /api/v1/extensions/{name}` removes one from a scope's default set
  and, with `purge=true`, deletes its files from the store. Adding or removing
  an Extension over REST needs the organization owner or operator role: any
  other caller gets `403` and nothing is written. So does
  `POST /api/v1/extensions/publish`, except for an Extension that carries
  nothing but site packs, whose publication waits for a person's approval of
  each pack instead (`specs/Extensions.md`, "Promotion and publication").

Enablement/resolution response shape (as returned when a session is created or
inspected):

```json
{
  "effectiveExtensions": [
    { "name": "figma-wireframing", "version": "1.0.0", "source": "repo-fragment", "options": {} }
  ],
  "excluded": [
    {
      "name": "old-metrics",
      "reason": "disabled",
      "remediation": "…",
      "remediationFile": "ah-db://acme/old-metrics"
    },
    { "name": "priv-egress", "reason": "policy-pin" },
    { "name": "paid-thing", "reason": "not-entitled" }
  ]
}
```

#### Sandbox Profiles

☐ Planned (SBP-M8). The REST projection for editing
[sandbox profiles](../Sandboxing/Sandbox-Profile-Catalog.md): the
`sandbox-profiles.<name>.*` keys of the `sandbox-profiles` config fragment
across the `tenant` | `team` | `workspace` | `repo` scopes. The WebUI editor
and the TUI settings dialog use it. The write-target rules it implements are in
[Sandbox Profile Catalog § Editing projections and write targets](../Sandboxing/Sandbox-Profile-Catalog.md#editing-projections-and-write-targets).
Every request names its context (`workspaceId`, optional `repoId`), because a
profile name resolves in the consumer's scope.

- `GET /api/v1/sandbox-profiles?workspaceId=…[&repoId=…]` → the profiles that
  resolve in this context: `name`, `description`, `kind`, `builtIn`,
  `overrides`, `revision` (digest of the normalized definition) and
  `consumerCount`.

- `GET /api/v1/sandbox-profiles/{name}?workspaceId=…[&repoId=…]` → the
  effective definition, field by field:

  ```json
  {
    "name": "public-intake",
    "revision": "sha256:…",
    "fields": {
      "network": {
        "value": "allowlist",
        "source": { "scope": "tenant", "fragment": "sandbox-profiles" },
        "pinnedBy": null,
        "defaultTarget": { "scope": "tenant" },
        "alternativeTargets": [{ "scope": "workspace", "scopeKey": "ws_…" }]
      },
      "limits.memory-max": {
        "value": "4g",
        "source": { "scope": "workspace", "scopeKey": "ws_…", "fragment": "sandbox-profiles" },
        "pinnedBy": { "scope": "tenant" },
        "defaultTarget": null,
        "alternativeTargets": []
      }
    }
  }
  ```

  `defaultTarget` is `null` when the field is pinned or no layer that sets it
  is writable by the caller. Only layers the caller may write appear as
  targets.

- `GET /api/v1/sandbox-profiles/{name}/consumers?workspaceId=…[&repoId=…]` →
  the blast radius: every scheduled task, trigger binding, execution profile,
  delegated agent and fleet member that resolves this profile, each with
  `affected: false` when it is pinned to an older revision.

- `PATCH /api/v1/sandbox-profiles/{name}` → set or unset fields at one explicit
  target layer:

  ```json
  {
    "target": { "scope": "workspace", "scopeKey": "ws_…" },
    "set": { "egress-allowlist": ["api.github.com"] },
    "unset": ["limits.pids-max"],
    "expectedVersion": 7
  }
  ```

  The target is required, and the server never chooses one implicitly. The
  response is the new effective definition and `revision`.

- `POST /api/v1/sandbox-profiles` → create a profile
  (`{ "name", "target", "definition" }`), typically with `extends`.

- `DELETE /api/v1/sandbox-profiles/{name}?scope=…&scopeKey=…` → remove one
  layer's definition of the profile.

Errors (Problem+JSON): `403` when the caller cannot write the target or the
field is pinned (`pinnedBy` names the pinning layer); `409` on an
`expectedVersion` mismatch, or on a `DELETE` that would leave consumers
unresolvable (they are listed); `422` on validation errors, including reserved
built-in names, `extends` cycles and unknown keys, each naming its field.

#### Execution Profiles

✓ [Execution profiles](../Execution-Profiles.md) resolve from the caller's
organization, team and (when the request names one) workspace configuration
layers — the `execution-profiles` fragment of each — as a session of that team
and workspace resolves them. The caller's team is its active team, re-verified
against live membership; another team's workspace or revision answers `404`.

- `POST /api/v1/execution-profiles/preview`
  (`ExecutionProfilePreviewRequest { profile?, revision?, workspace?, overrides?, launch? }`)
  → `200` `ExecutionProfilePreview`: the resolved `fields` with their `origins`
  (a layer's scope, trust tier and source; a published revision; a binding;
  an explicit override; an inline launch field), the pinned `sandbox` profile,
  the `workspace`, the dependency `closure` (materializer, snapshot, source
  commit, plan isolation, and each repository with its `reasons` and `inGrant`),
  `executorRequirements`, `requiredConnections`, the `revision` the profile
  would publish as, field-level `diagnostics` (`field`, `code`, `severity`,
  `message`, `origins`) and `launchable`. `launch` is a `CreateTaskRequest`
  normalized to an anonymous profile; a field it sets that the profile also
  sets without an explicit override is an `ambiguous-field` error. Any team
  member. **Pure**: the server clones and fetches nothing, starts no process,
  releases no credential, registers no subscription and creates no task; the
  closure is planned from the workspace source's last recorded resolution, and
  is absent with a `closure-unavailable` warning when there is none.
- `POST /api/v1/execution-profiles/{name}/publish`
  (`PublishExecutionProfileRequest { workspace? }`) → `201` with the new
  `ExecutionProfileRevision { revision, name, schemaVersion, document,
publishedBy, publishedAt, created }`, or `200` with the existing one when the
  team already published the same content. Needs `ManageTeamResources`
  (`403` otherwise). A profile that does not resolve to a launchable contract
  is `422` with its diagnostics. Published revisions are immutable.
- `GET /api/v1/execution-profile-revisions/{revision}` → the team's published
  revision, verified against its content address; `404` when the team has none.
- ✓ `GET /api/v1/tasks/{id}/execution-contract` → the `ExecutionContractRecord`
  the task was admitted under (WA5): `{ id, digest, contract, origins, caller
{ kind, reference? }, taskId?, sessionId?, parentContractId?,
idempotencyKey?, createdAt }`, where `contract` is the content-addressed
  `ExecutionContract` (`schemaVersion`, `profile?`, `profileRevision?`,
  `fields`, `workspace?`, `sandbox?`, `closure?` with each repository's
  commit, `grants`, `launchSlot?`, `policyRevision`). The same visibility as
  the task; `404` for a task admitted before contracts existed.
- ✓ `GET /api/v1/sessions/{id}/execution-contract` → the contract the session
  launches under: its own (an SDK sub-session's, an operation's), else its
  task's. The same visibility as the session. A record carries `binding`
  when a binding started the launch (`schedule:<id>`,
  `conversation:<channel-id>`; a child's is its parent's), and
  `caller.kind` is `conversation` for an inbound conversation message.
- ✓ `GET /api/v1/binding-budgets/{binding}` → the binding's `BindingLedger`
  (WA5, [Execution Profiles](../Execution-Profiles.md#binding-budgets)):
  `{ binding, unit, total?, spent, childSpent, remaining?, exhausted,
unpricedSessions, tasks: [{ taskId, contractId, spent, childSpent, sessions:
[{ sessionId, status, child, spent, terminal }] }], unfinishedObligations:
[{ taskId, sessionId, status, child }] }`. `PUT` with
  `PutBindingBudgetRequest { unit?, total }` sets the lifetime ceiling
  (raising it is the top-up) and answers the ledger; `DELETE` removes it
  (`204`; `404` without one). `binding` is `schedule:<id>` or
  `conversation:<channel-id>` (`400` otherwise). Organization owner or operator
  (`403` otherwise). An exhausted binding's next launch is refused with `422`
  `admission_refused`, diagnostic `binding-budget-exhausted`.
- ✓ `GET /api/v1/conversation-dispatches?state=&limit=` →
  `ConversationDispatchList { items }`, oldest first: each inbound
  conversation message dispatched onto a task (WA5,
  [External Conversation Routing](../External-Conversation-Routing.md#conversation-dispatch)),
  `{ id, channelId, channelType, conversationId, seq, approval, state, taskId?, reply?,
refusal?, decidedBy?, outboundMessageId?, deliveredAt?, createdAt }` with
  `state` one of `launching`, `running`, `refused`, `ready`, `draft`,
  `approved`, `rejected`, `delivered`. `POST
/api/v1/conversation-dispatches/{id}/approve` and `…/reject` decide a
  draft reply (`409` when it is not a draft); an approved reply is delivered
  once every earlier reply of its conversation is. Organization owner or
  operator.

#### Marketplace

- `GET /api/v1/marketplace/extensions` → browse the offered Marketplace catalog
  (signed registry + admin-managed offered set), each entry surfacing its
  declared capabilities and credential scopes (the audit surface).

  _Aliases kept for deployed clients (manager, 2026-11-27):_ the old names of the
  Extension routes are gone, with two exceptions, each kept only until its
  client moves:
  - `GET /api/v1/marketplace/extras` answers as `GET /api/v1/marketplace/extensions`
    for the deployed agent-harbor.com website, whose marketplace browser calls
    it. This alias is temporary: the website's source calls the new route, and
    the alias is removed once that build is deployed (M9g of the Status Row
    plan;
    issues/2026-11-28-drop-the-marketplace-extras-alias-once-the-website-calls-the-extensions-route.org).
    Until then the browse response also carries its catalog under the old
    field name, `extras`, beside `extensions`; clients read `extensions`, and
    the old field goes with the alias;
  - `GET /api/v1/catalog/extras`, the paid-Extension SKU catalog the commercial
    platform serves (the `platform` workspace), keeps its name for the deployed
    platform clients
    (issues/2026-11-28-rename-the-platform-catalog-extras-route-once-its-clients-move.org).

The offered catalog is **refreshed by the general config reload** (below),
not a marketplace-specific RPC.

#### Config Reload

- `POST /api/v1/config/reload` → **admin-gated.** Trigger a general, hot
  server-configuration reload **without a server restart**. By default it
  reloads every reloadable subsystem; an optional body/query selects a subset.
  The response reports the per-subsystem effects. A non-admin or unauthenticated
  caller is refused (and audit-logged), mirroring the `publication.approve` gate
  posture. This endpoint establishes the `/api/v1/config/*` namespace — there is
  no pre-existing general server-config REST surface (`/api/v1/user/preferences`
  is per-user preferences and `/api/onboard/*` is the setup wizard, neither a
  server-config reload) — mirroring the CLI `ah config reload`.

  Request (optional — omit to reload all subsystems):

  ```json
  { "subsystems": ["marketplace"] }
  ```

  Response `200 OK`:

  ```json
  {
    "subsystems": {
      "marketplace": {
        "catalog": [{ "name": "repo-stats", "version": "1.1.0", "title": "Repository Stats" }],
        "diff": {
          "added": [{ "name": "repo-stats", "version": "1.1.0" }],
          "removed": [{ "name": "old-metrics", "version": "0.9.0" }]
        },
        "disabled": [
          {
            "name": "old-metrics",
            "reason": "removed-from-catalog",
            "remediation": "Navigate to https://example.com/extensions/repo-stats to install the replacement Extension.",
            "remediationFile": "ah-db://acme/old-metrics"
          }
        ]
      }
    }
  }
  ```

  - The **`marketplace` subsystem's contribution** re-scans the signed filesystem
    registry (`--marketplace <DIR>` / `AH_EXTENSIONS_MARKETPLACE`) and re-reads the
    offered set, returning the offered-catalog `added` / `removed` diff versus
    the previous snapshot. A `removed` in-use Extension drives the removal → disabled
    flow: dependent enablement rows transition to `state = disabled` (retained,
    not deleted) with the admin-supplied `remediation` (inline string) and/or
    `remediationFile` (file reference) — reported under
    `disabled` — so a session in progress is never silently broken.

#### Prevented-Halt Leaf Names

The names of the prevented-halt leaves, for a surface that cannot link Rust
([Prevented-Halts-Metric.md § Leaf counters and their names](../Prevented-Halts-Metric.md#leaf-counters-and-their-names)).
A session's published level (`SessionEvent::PreventedHalts`) carries leaf keys
and counts only; the WebUI's halts popup
([Session-Viewer-Status-Bar.md § Halts popup](../Session-Viewer-Status-Bar.md#halts-popup))
and its analytics view join them to this table by key and show no name it
does not hold. The server generates the answer from the one table in code,
`ah_analytics::prevented_halts::leaf` (`LEAVES`, `GROUPS` and their notes),
and adds nothing to it.

- `GET /api/v1/analytics/prevented-halt-leaves` → `200`
  `PreventedHaltLeafTable`, the same for every caller (it names causes and
  carries no session's data), under the analytics routes' authentication:

  ```json
  {
    "leaves": [
      { "key": "proxy.rate_limit", "name": "Rate limit waited out", "group": "proxy" },
      { "key": "safety.prompt", "name": "Safety prompt answered", "group": "safety" }
    ],
    "groups": [
      { "key": "proxy", "name": "LLM provider" },
      {
        "key": "stall",
        "name": "Stuck commands",
        "note": "Agent Harbor told the agent what the command was stuck on, and the agent got going again."
      }
    ]
  }
  ```

  (abridged: `leaves` holds every leaf of the table, in its order, which is
  the order a surface lists leaves in; `groups` every group, in the spec's
  order.) A leaf's `group` is the `<source>` part of its key; a leaf whose
  `group` names no entry of `groups` (`safety`, a source with one leaf) is
  never headed. `note` is absent for a group the spec gives no note. A
  publication key the table does not hold (one a newer host counts) is listed
  under its key.

#### OpenTelemetry Export Health

The host's OpenTelemetry exporters, for the WebUI's telemetry health view
([OpenTelemetry-Observability-Export.md](../OpenTelemetry-Observability-Export.md)
§ "REST and WebUI Diagnostic Surface"). Both routes are **host-administrator
only**: an administrator on a single-tenant server (its local owner is one), only
a platform administrator on a multi-tenant server, because the status lists every
exporter process on the host and the self-test sends traffic to the host's
collector with the host's credentials. A refusal is `403` and audit-logged; an
unauthenticated caller is `401`. Neither route is in the SDK token allowlist.
Neither response carries a header, a credential value or the self-test's canary.

- `GET /api/v1/telemetry/otel/status` → `200` `TelemetryOtelStatusResponse`, the
  `ah telemetry status --json` document in camelCase:

  ```json
  {
    "configured": {
      "enabled": true,
      "preset": "langfuse",
      "protocol": "otlp-http",
      "endpoint": "https://cloud.langfuse.com/api/public/otel",
      "source": "configuration"
    },
    "processes": [
      {
        "component": "llm-api-proxy",
        "pid": 4242,
        "instance": 0,
        "preset": "langfuse",
        "protocol": "otlp-http",
        "endpoint": "https://cloud.langfuse.com/api/public/otel",
        "startedAtUnixMs": 1762700000000,
        "updatedAtUnixMs": 1762700005000,
        "state": "active",
        "queueDepth": 3,
        "maxQueueSize": 4096,
        "exportedSpans": 120,
        "exportedMetricPoints": 48,
        "droppedItems": 7,
        "dropped": [{ "signal": "spans", "reason": "queue_full", "count": 7 }],
        "redactionsApplied": 2
      }
    ],
    "totals": {
      "activeExporters": 1,
      "queueDepth": 3,
      "exportedSpans": 120,
      "exportedMetricPoints": 48,
      "droppedItems": 7,
      "redactionsApplied": 2
    }
  }
  ```

  `configured` is the daemon's own table (absent when none is configured; its
  `error` names why it cannot export, such as a missing credential variable).
  `state` is `active`, `stale` (the process died without stopping its exporter) or
  `stopped`; `totals` sum the active exporters.

- `POST /api/v1/telemetry/otel/test-export` (optional body `{ "timeoutSecs": 15 }`,
  1–60) → run the canary self-test of `ah telemetry test-export` against the
  daemon's table: a synthetic `ah.campaign` → `ah.session` → LLM span trace whose
  prompt carries a fresh canary secret, shielded before serialization and sent to
  the configured collector. `200` `TelemetryOtelTestExportResponse`:

  ```json
  {
    "ok": true,
    "accepted": true,
    "canaryReplaced": true,
    "endpoint": "http://127.0.0.1:4318",
    "preset": "custom",
    "exportedSpans": 3,
    "expectedSpans": 3,
    "exportedMetricPoints": 4,
    "droppedItems": 0,
    "canaryRedactions": 1,
    "traceId": "0af7651916cd43dd8448eb211c80319c"
  }
  ```

  `ok` is false, with `error` naming the failed check, when the collector did not
  accept every span or the canary was not replaced. `400` for an out-of-range
  `timeoutSecs`; `409` when no table is configured or a self-test is already
  running; `422` when the table cannot export (validation error or missing
  credential variable).

#### Session Telemetry Ingest

Where a process inside a session's local sandbox (the request-capture wrapper)
sends the telemetry it cannot export to the collector itself
([OpenTelemetry-Observability-Export.md](../OpenTelemetry-Observability-Export.md)
§ "Exporter Lifecycle", "Telemetry from inside a sandbox"). The session reaches it
on the daemon's session listener, as `AH_TELEMETRY_RELAY`. The routes are
OTLP/HTTP itself ([OTLP/HTTP](https://opentelemetry.io/docs/specs/otlp/#otlphttp)),
so an OTLP exporter only points its endpoint here:

- `POST /api/v1/telemetry/otel/ingest/v1/traces` (`ExportTraceServiceRequest`)
- `POST /api/v1/telemetry/otel/ingest/v1/metrics` (`ExportMetricsServiceRequest`)

The body is binary protobuf (`Content-Type: application/x-protobuf`), at most 16
MiB. The only credential is the session's capability token
(`Authorization: AhSessionToken <token>`), of a session that exists, ended or
not. Any other credential, and none, is `401`, on the session listener and on the
main port. A single-user daemon only. The daemon exports what it receives to the
token's session's own collector, and to nothing else. It re-applies that
session's content policy and shield, sets every span's `ah.session_id` to the
token's session, and keeps the trace context. Answers:

- `200` with the OTLP response message: queued for export;
- `200` with a partial success rejecting every item: the session's configuration
  exports no telemetry;
- `400`: the body is not the signal's OTLP message;
- `413`: the body is too large;
- `415`: another media type (OTLP/JSON is not accepted);
- `503`: the session's configuration cannot be resolved, or its exporter cannot
  start.

approval: pending (operator decision 2026-12-04, relayed by fm-mgr: sandboxed capture spans reach the collector through the session listener)

#### Inbound Email

- `POST /api/v1/inbound-email/messages` → the provider-neutral inbound message
  API through which mail adapters (the hosted Cloudflare Email Worker, an
  operator's MTA hook) deliver raw RFC 5322 messages, with the SMTP envelope in
  `X-AH-Envelope-*` headers and an HMAC-SHA256 request signature
  (`X-AH-Signature`) under a per-adapter key. Not a user endpoint: it is exempt
  from session / tenant authentication and authenticates every request by its
  signature. Answers `202`, `400`, `401`, `413` or a retryable `503`. The
  authoritative contract — headers, canonical signing string with a test
  vector, retry deduplication, sender verification — is
  [Communication-Channels.md §"The inbound message API"](../Communication-Channels.md#inbound-email-agent-mailboxes).
- `/api/v1/login-mailboxes` (Inbound Email M3B) → owner-scoped login mailboxes: the forwarding
  address of one credential account of the caller, and the pending logins a login driver opens on
  it. User sessions only (an `ah login` JWT, a user API key, a hosted browser session); a
  task-scoped SDK token or an executor credential is `403`, no authenticated user is `401`, and
  another user's or organization's mailbox is `404` (an organization `owner` or `operator` role
  grants nothing). Every response carries `Cache-Control: no-store`; refusals are Problem+JSON
  whose `type` ends in the code below. A server without `[inbound-email]` (`mail-domain` or
  `address-template`) answers every route `404 inbound-mailboxes-not-configured`. Store failures
  are `503 login-mailbox-unavailable` with `Retry-After`.

  | Method and path                                               | Body                     | Success                                                                                                                                                                                                                                                           | Refusals                                                                                                                     |
  | ------------------------------------------------------------- | ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
  | `POST /login-mailboxes`                                       | `{account, slug?}`       | `201 {account, slug, address, registeredAt}`                                                                                                                                                                                                                      | `400 invalid-account`, `invalid-slug`, `slug-too-long`, `invalid-request`; `409 login-mailbox-exists`, `login-mailbox-limit` |
  | `GET /login-mailboxes`                                        | —                        | `200 [{account, slug, registeredAt, rotatedAt, pendingLogin}]`                                                                                                                                                                                                    |                                                                                                                              |
  | `GET /login-mailboxes/{account}`                              | —                        | `200` (one item)                                                                                                                                                                                                                                                  | `404 login-mailbox-not-found`                                                                                                |
  | `POST /login-mailboxes/{account}/rotate`                      | —                        | `200 {account, slug, address, registeredAt}`                                                                                                                                                                                                                      | `404`                                                                                                                        |
  | `DELETE /login-mailboxes/{account}`                           | —                        | `204`                                                                                                                                                                                                                                                             | `404`                                                                                                                        |
  | `POST /login-mailboxes/{account}/pending-logins`              | `{profile, ttlSeconds?}` | `201 {nonce, profile, senderDomains, expiresAt}`                                                                                                                                                                                                                  | `400 unknown-sender-profile`, `invalid-ttl` (60-900, default 300), `invalid-request`; `404`                                  |
  | `POST /login-mailboxes/{account}/pending-logins/{nonce}/take` | —                        | `200 {nonce, senderDomain, link?, code?, consumedAt}`; on the hosted platform `200 {nonce, senderDomain, sealedMail, consumedAt}`, where `sealedMail` is the held mail sealed to the owner's public key and `link`/`code` are absent; `204` while nothing is held | `410 pending-login-gone`; `503 login-mail-key-mismatch`; `404`                                                               |
  | `DELETE /login-mailboxes/{account}/pending-logins/{nonce}`    | —                        | `204`                                                                                                                                                                                                                                                             | `410 pending-login-gone`; `404`                                                                                              |
  | `GET /login-mailboxes/{account}/arrivals?since=`              | —                        | `200 [{arrivedAt, senderDomain, authenticated, outcome}]` (metadata only)                                                                                                                                                                                         | `400 invalid-request` (`since` not RFC 3339); `404`                                                                          |
  | `POST /login-mailboxes/{account}/activate`                    | the verification record  | `200` (the mailbox, `channelState: active`)                                                                                                                                                                                                                       | `400 verification-incomplete`, `confirmation-domain-refused`; `409 verification-failed`, `login-mailbox-active`; `404`       |

  The address appears only in the setup and rotate answers (the server keeps only its token's
  SHA-256); the link or code only in the take answer, which consumes the login. Setup is capped
  per user (`inbound-email.max-login-mailboxes-per-user`, default 50). A pending login names a
  sender profile — built-in `claude`, `openai`, `cursor`, `google-forwarding-confirmation`,
  `yahoo-forwarding-confirmation` (M23 part B), `proton-forwarding-confirmation` (M23 part C), or a
  deployment-defined `[[inbound-email.login-sender-profiles]]` entry — never raw sender domains;
  opening one supersedes the mailbox's previous login. Rotate and revoke close the open login and
  delete its held mail in the same transaction. M23 Tier 2 part T2A adds the channel state: setup
  takes an optional `channelState` (`active`, the default, or `pending-verification`); the views
  carry `channelState` and `activatedAt`; on a `pending-verification` mailbox a `purpose: login`
  open with a login sender profile is `409 channel-not-active`, while an open with `purpose: probe`
  (the take wipes the link or code) or a forwarding-confirmation profile — including
  `custom-forwarding-confirmation` with its `confirmationSenderDomain` — is allowed; `arrivals`
  reads the mailbox's metadata-only arrival record (24-hour retention) and `activate` moves it to
  `active` after the scope and delivery gate, checking the record against the probe the server saw
  taken and the arrival record. Contract:
  [Email-Login-Link-Forwarding.md § Production Login-Mailbox Entry Point](../Email-Login-Link-Forwarding.md#production-login-mailbox-entry-point);
  the OpenAPI document lists the routes under the `login-mailboxes` tag.

#### Remote LLM Proxy

The server is the authority a remote `llm-api-proxy serve-remote` defers to
([Remote-LLM-Proxy-Trust.md](../Remote-LLM-Proxy-Trust.md) § Device authentication,
§ Certificate distribution). Routes live under `/api/v1/llm-proxy`, on the
open server only (a remote proxy serves one user's or one team's devices;
hosted multi-tenant proxying is a non-goal). User routes need REST
authentication configured on the server: a server that authenticates nobody
answers `403` `llm_proxy_requires_authentication`, because anyone reaching it
could mint tokens for a proxy that injects real credentials. Every row is
scoped to the caller's organization. Contract types:
`ah_rest_api_contract::llm_proxy`; schemas in `public-repo/api/openapi.json`.

Tokens are 256 random bits, base64url, with a kind prefix: `ahpx_` (device
proxy token) and `ahps_` (proxy service token). The server stores only the
SHA-256 of a token; its value appears once, in the issue response.

- `POST /api/v1/llm-proxy/device-tokens` (user session) → `201`
  `IssuedLlmProxyToken`. Body `{ "device_id": "<32 lowercase hex>", "label"?:
"...", "expires_in_seconds"?: 3600..31536000 }` (default 90 days). A revoked
  device is refused with `403` `llm_proxy_device_revoked` until it is allowed
  again.
- **Plain HTTP.** Both issuing routes (`device-tokens`, `service-tokens`)
  answer `403` `llm_proxy_plain_http_refused` to a request that reached the
  server over plain HTTP from another host: the peer address is not a
  loopback address, or the peer is a loopback front end whose
  `X-Forwarded-Proto` has an `http` entry and whose `X-Forwarded-For` is
  missing or has an entry that is not a loopback address (a front end appends
  the real client to whatever the client sent). Forwarding headers are consulted only from a loopback
  peer, and only to refuse. The server has no TLS listener
  of its own, so a TLS deployment terminates TLS in a front end on the same
  host. The server configuration key `llm-proxy.allow-plain-http = true`
  (`ah-rest-server --config`, or the configuration `ah server start` loads)
  lifts the refusal for a network the operator trusts
  ([Remote-LLM-Proxy-Trust.md § Device authentication](../Remote-LLM-Proxy-Trust.md#device-authentication),
  decision Q29).
- `GET /api/v1/llm-proxy/tokens[?kind=device|service][&device_id=...]` (user
  session) → `{ "tokens": [LlmProxyTokenSummary] }`, newest first: id, kind,
  device, label, issuing user, times, `device_revoked` and `active`; never a
  value or digest. An organization owner or operator sees every token, a
  member the device tokens they issued.
- `DELETE /api/v1/llm-proxy/tokens/{token_id}` (user session) → `200` the
  summary, revoked. A token the caller may not manage answers `404` like a
  missing one.
- `POST /api/v1/llm-proxy/devices/{device_id}/revoke` (owner/operator; optional
  body `{ "reason": "..." }`) → `200` `{ "device_id", "revoked": true,
"revoked_at", "tokens_revoked" }`. Revokes every token of the device and
  refuses it new ones. The device id is the one the issuing session reports,
  so a device revocation stops that id only; cutting off a person also needs
  their session or API key revoked.
- `POST /api/v1/llm-proxy/devices/{device_id}/allow` (owner/operator) → `200`
  `{ "device_id", "revoked": false, ... }`. The device may be issued tokens
  again; its revoked tokens stay revoked.
- `POST /api/v1/llm-proxy/service-tokens` (owner/operator) → `201`
  `IssuedLlmProxyToken`. Body `{ "name": "...", "expires_in_seconds"?: ...,
"scopes"?: ["account-limits:write", "account-limits:read", "llm-usage:write"] }` (no expiry and no scope by default;
  an unknown scope is `400`). `account-limits:write` lets the proxy post its
  limit observations to `POST /api/v1/account-limits/observations:batch`
  (Account Limits Dashboard AL15; used from AL17). `account-limits:read` lets it read
  `GET /api/v1/account-limits/{account_id}/history` and no other route (the unspent-limits-loss
  exporter, Loss Metrics LSM2b). `llm-usage:write` lets it post the
  usage records of the requests it serves to `POST /api/v1/llm-proxy/usage`
  (LRC-REQ1), and poll for and answer the context-breakdown asks of the
  sessions it serves (LRC-REQ4, below). Token listings carry the
  `scopes`. The proxy reads it from a file only it can read
  (`--server-service-token-file`, mode `0600`).
- `POST /api/v1/llm-proxy/tokens/introspect` (**proxy service token only**:
  `Authorization: Bearer ahps_...`; tenant-exempt, the handler authenticates)
  → `200`. Body `{ "token": "ahpx_..." }`. After
  [RFC 7662](https://www.rfc-editor.org/rfc/rfc7662): an active token answers
  `{ "active": true, "token_id", "device_id", "user_id"?, "org_id",
"expires_at" }`; anything else answers `{ "active": false, "reason":
"unknown" | "revoked" | "expired" }` — an answer, never an error a client
  could take for a transient failure. A token of another organization is
  `unknown`. Every other credential (no header, a user session, an API key,
  a device token, a revoked or expired service token) gets `401`
  `llm_proxy_service_token_required`.
  Introspection, and the service-token check of both service routes, only
  read, and read through the database's read pool (`Database::read_pool`):
  on a SQLite database, read-only connections that no writer holds, which
  under WAL see every committed write and never wait for a writer. The proxy
  fails closed when introspection stalls, so it must not queue behind the
  server's writes: a session import's index writes once left the shared pool
  with no idle connection and stalled introspection for seconds
  (Fleet-Session-Archive FSA13).
- `PUT /api/v1/llm-proxy/registration` (**proxy service token only**) → `200`
  `LlmProxyRegistration`. Body `{ "url": "https://...", "sha256": "<CA DER
SHA-256, lowercase hex>", "not_after", "rotated_at", "name_constraints": {
"permitted_dns": [...], "permitted_ip": [...], "excluded_dns": [...],
"excluded_ip": [...] } }` (unknown fields refused, so no key can be sent).
  The proxy pushes it at start and after every CA rotation; one report per
  organization, replaced by each push. Optional, when the proxy serves a
  credential store of an enrolled vault device: `vault_device` (that
  device's vault id, 32 lowercase hex), `vault_fingerprint` (lowercase hex
  SHA-256 of the vault's identity Ed25519 public key, which every device of
  the vault shares) and `held_accounts`, `[{ "agent", "account",
"holder_device", "since", "state", "state_changed_at" }]` (at most 512)
  with `state` one of `ok`, `refreshing`, `refresh_unavailable`,
  `needs_login`, `reuse_detected`: the rotating logins the proxy host
  holds, names and states only (never a token or a token hash), pushed
  again whenever the set or a state changes. `held_accounts` without
  `vault_device` and `vault_fingerprint` is refused. A device hands its
  rotating logins to `vault_device` and compares `held_accounts` names with
  its own accounts only when `vault_fingerprint` is its own vault's
  ([Remote-LLM-Proxy-Held-Login-Custody.md § Sync of held logins](../Remote-LLM-Proxy-Held-Login-Custody.md#sync-of-held-logins)).
  Optional too, `custodian`: `{ "limit_view": "fresh"|"stale"|"missing",
"limit_view_written_at"?, "limit_view_note"?:
"written"|"no_sync_server"|"sync_server_unreachable", "custodian_sync":
"ok"|"stale"|"failing"|"never", "custodian_sync_succeeded_at"? }`, the
  health of the custodian's unattended sync and of the limit view the proxy
  reads (decisions Q75 and Q86 of
  [Vault-Account-Registry.md](../Vault-Account-Registry.md#the-custodian-syncs-unattended-the-proxy-reads-the-view-q75)),
  stored with the other custody fields; a value outside these lists is
  refused (`400`). States and times only.
- `GET /api/v1/llm-proxy/registration` (user session) → `200`
  `LlmProxyRegistration` (the pushed fields plus `updated_at`), `404` when no
  proxy registered. This is the authenticated fingerprint report a device
  verifies the CA the proxy serves against.
- `POST /api/v1/llm-proxy/usage` (**proxy service token with the `llm-usage:write`
  scope**; tenant-exempt, the handler authenticates) → `200` `{ "accepted": N,
"refused": M }`. Body `{ "items": [{ "capture_session_id", "ah_session_id",
"device_id", "token_sha256", "record"?: SessionLlmUsageEvent, "seq"?: integer }] }`
  (at most 500 items, unknown fields refused): the usage record of one request the
  proxy served under a capture session, or, without `record`, the notice that the
  capture session was opened. `seq` is the record's number in its capture session,
  from 1 ([LLM-Request-Capture.md LRC-REQ1](../LLM-Request-Capture.md#lrc-req1),
  "Record numbers"); a notice has none, and a proxy that predates it sends none. `token_sha256` is the SHA-256 of the device proxy token the
  capture session is bound to, as the proxy authenticated it; the item's owner is
  that token's issuing user (or, for a token issued without a user, its device).
  For a session the hub holds a row for, only an item of the session's launcher
  on record (the creator of its task; for a direct session, the user its first
  registration was authenticated as) is taken; it replaces a binding anyone else
  made before the row existed, and that binding's records are dropped. A session
  with no row is bound
  to the owner of its first item, for a day after that owner's last item. Not
  attached, and counted in `refused`:
  - an item whose token is not a device token of the proxy's organization for its
    `device_id`;
  - an item for a session another user launched or another owner is bound to;
  - an item the hub's bounds have no room for.

  The hub keeps each session's binding in its database (table
  `llm_proxy_usage_bindings`) and reloads the bindings of the past day when it
  starts, so a restart does not cut a bound session's owner off its stream
  until the next item (operator decision, 2026-11-18: "Persist bindings in the
  DB"; [LLM-Request-Capture.md LRC-REQ1](../LLM-Request-Capture.md#lrc-req1),
  "A binding outlasts a hub restart"). The stored time of the owner's last item
  is refreshed at most every ten minutes, and a binding's row is deleted when
  the binding goes. The hub keeps each session's records
  in memory, and unless it stores them (**Stored records**, below) a restart
  loses them: at most 4096 records and 4 MiB per session. Each owner may hold at most 1024 sessions and 16 MiB per
  organization, its records and the live channel's buffered copies of them
  counted; an owner over that drops its own least recently used session, never
  anyone else's. Each organization may hold at most 64 MiB, its live channel's
  buffer included, and the hub 512 MiB in all; past either cap, new items are
  refused. This leaves a denial of service within one organization, chosen over
  eviction: several of its users together (four at the per-owner limit) can fill
  its 64 MiB, after which every new item of that organization is refused until
  their sessions expire (a day after each owner's last item). No organization
  can fill another's share, and no user can evict or take over another's
  records. It forwards them on
  `GET /api/v1/sessions/{ah_session_id}/events` ([Logs and Events](#logs-and-events),
  "Usage records"). A token without the scope is `403`. A malformed item refuses
  the whole batch with `400` and a problem body carrying the stable code
  `"code": "llm_usage_item_invalid"` and `"itemIndex"`, the item's position in the
  batch from 0, whose `detail` names that index and the field, never the record's
  content (the proxy splits a refused batch to isolate the item, and logs the code
  and message): an empty or over-long id, a malformed `token_sha256`, a
  record naming another session, a record with an empty `requestId`, or a record
  field over its bound (`requestId`,
  `role`, `source`, `model`, `account` and `providerHost` at most 256 bytes;
  `windowHeaders` a JSON object of at most 64 string values in 8 KiB;
  `usage.raw_provider_usage_json` at most 16 KiB; the record at most 32 KiB). A
  producer reduces a record to these bounds instead of losing it, and marks what it
  reduced ([LLM-Request-Capture.md LRC-REQ1](../LLM-Request-Capture.md#lrc-req1),
  "Records within the hub's bounds"). A body nested more than 127 levels deep
  is not read: the whole batch is refused with `400` and no `code`. The
  proxy posts them when it verifies tokens with this server
  (`--token-verifier server:URL`)
  ([LLM-Request-Capture.md LRC-REQ1](../LLM-Request-Capture.md#lrc-req1)).

  **Stored records** (`llm-proxy.persist-usage`, off by default;
  [LLM-Request-Capture.md LRC-REQ7](../LLM-Request-Capture.md#lrc-req7)).
  With the setting on, the hub writes a post's records as rows of
  `llm_proxy_usage_records` with one batched `INSERT … ON CONFLICT DO NOTHING`
  in one transaction, and answers only after it commits. A row is unique on
  (organization, session, `requestId`) and keeps the record's `seq`, its
  capture session and its owner. The answer covers the whole post: `200` means
  every record in it is committed, and the hub never answers `200` for a post
  part of which is not. A record whose row exists is a re-post: it is counted in
  `accepted` and neither stored nor forwarded again. An item without `record`
  (a capture session's notice) is not stored as a usage row; the binding it
  makes is stored as above. The hub gives the commit at most 5 seconds and
  answers `503` with `Retry-After` when it cannot commit within that; it
  answers `429` with `Retry-After` when its writer is saturated and it does not
  try. A busy hub never answers a final `4xx`. After a restart, the session's
  stored rows are served on `GET /api/v1/sessions/{ah_session_id}/events`,
  ordered by capture session and `seq`, before the live records; a record the
  rows carried is not sent again from the live channel. A row is deleted
  `llm-proxy.usage-retention-days` days after it was written (default 30), by
  a sweep the hub runs at start and hourly, and at once with its session when
  the session is deleted through `DELETE /api/v1/sessions/{id}`. The `503` and
  `429` answers carry `Retry-After: 1` and `retryAfterSeconds` in the problem
  body; at most four posts commit at once. With the setting off, nothing is stored and a
  restart loses the records no reader has taken; the reader sees a `seq` gap.

  **The hub answers in time.** The proxy gives a post 10 seconds
  (`DEFAULT_SERVER_TIMEOUT`), so the hub answers well within that while it is
  busy writing. Every lookup the post makes reads through the database's read
  pool (`Database::read_pool`, as introspection does): the service-token
  check, each item's device token, and the launchers on record of all the
  batch's sessions, which one statement reads (each of `sessions`, `tasks` and
  `direct_sessions` by its key; `direct_sessions` only off a multi-tenant
  server) in the organization's tenant read transaction. A read on the shared
  pool would wait for every SQLite writer queued for the write lock, each
  holding a pooled connection. Every read of one session's launch parameters
  is an index search (`idx_task_launch_params_session`), never a scan.

  **The proxy's backlog.** The proxy holds every item it has not delivered
  in a backlog, in the order it produced them, and each post carries the
  oldest of them: at most 500 items and 1 MiB of their JSON (one item
  alone may be larger). A post that got no answer (a timeout, a refused or
  reset connection) or a transient one (`408`, `429`, `5xx`) leaves its
  items at the front of the backlog, and the proxy posts the front again
  after a wait of 1 s, doubling after each failed post to at most 30 s. Once
  the hub takes a post, the wait is over: the next items go at once. The
  proxy gives up on no item for its number of posts or its age, so an outage
  of any length loses only what the backlog has no room for. Any other answer
  is final: a refusal (`401`, `403`) or another status drops the post's
  items. While it waits, and while a post is in flight, the proxy keeps
  moving items from its request-side queue (4096 items; a full queue drops
  and counts an item, never delaying a request) into the backlog.

  The backlog holds at most 32,768 items and 32 MiB (each item counted at its
  JSON size). That is eight times the queue, and at one proxy's rate during
  the outage of 2026-11-22 (395 records in under six minutes) about seven
  hours of records; the byte bound caps its memory, and its file below, even
  when records are at their 32 KiB bound. An item that does not fit drops the
  oldest items not in a post in flight first; they are counted and logged.

  **Kept across a restart.** While the hub does not take its posts, the
  proxy keeps the backlog in `usage-backlog.json` in `serve-remote
--state-dir`, the directory `serve-remote` already requires: from the first
  failed post until the backlog is empty again it rewrites the file at most
  every 5 seconds when the backlog changed, and removes it once the backlog
  is empty. The file is `{"format": "ah-usage-backlog/v1", "items": [...]}`,
  the items as posted, oldest first, written atomically (a fresh temporary
  file at mode `0600`, synced and renamed over the old one). A proxy that
  starts with the file posts its items before any new one. A file that
  cannot be read safely (a symlink, a file of another owner or with a group
  or other permission bit, one larger than 64 MiB), that does not parse or
  that has another format is logged and removed, and a malformed item in it is
  dropped and counted; neither stops the proxy from starting. The file adds
  no item to the bounds: what it lists beyond them drops its oldest items, as
  above. A crash during an outage loses at most the items of its last 5
  seconds.

  **Re-posts.** The proxy cannot tell whether the hub took a post it got no
  answer for, and a proxy that restarts re-posts what its file lists even
  when a post took some of it before the restart; so the hub takes a re-post
  idempotently, by the record's `requestId`: a record
  whose request id the session's backlog on the hub already holds is counted
  in `accepted` and neither queued nor forwarded again. Each record is
  therefore forwarded once whether or not the hub took the first post, or
  took part of it (the server drops a handler whose client went away, and the
  items it attached stay). A record no longer in the session's backlog on the
  hub (dropped off its front by the bounds, or lost with a hub restart) is not
  recognized; readers still count each request id once. A post that the hub
  refused at connect time never reached it, so its re-post is a first
  delivery. The proxy posts its backlog in order, so a session's notice and
  records reach the hub in the order it produced them, however long the
  outage. No field carries this: every proxy sends a `requestId` and the hub
  has always required one, so a proxy and a hub of either version work
  together, and against a hub that does not de-duplicate a re-posted record
  is forwarded twice and counted once.

  **Diagnostics.** The proxy logs every post that got no answer with its
  whole error chain (whether it timed out, was refused or was reset) and the
  number of failed posts in a row, every transient answer with its status,
  the hub's first final answer after failed posts (how many failed, and how
  many items the backlog holds), the first refusal (naming the scope the
  token needs), a post another final answer drops with its record and notice
  counts, the answer and up to eight of its sessions, and the items the
  backlog drops for room with the same counts, at most once per post. A
  backlog file it cannot write is logged at warn level once, until a write
  succeeds again. The hub logs at warn level every post that fails (with its
  error), that takes 2 seconds or longer (a fifth of the proxy's limit), or
  that it drops unanswered because the client went away, each with its
  latency in milliseconds and its item count; other posts at debug level.

- `GET /api/v1/llm-proxy/context-requests[?wait=<seconds, 0..30>]` (**proxy
  service token with the `llm-usage:write` scope**; tenant-exempt, the handler
  authenticates) → `200` `{ "requests": [{ "id", "ah_session_id",
"capture_session_id", "request_id"?, "refresh", "deadline_ms" }] }` (at most 8
  entries; empty when `wait` elapses with none). This is how the hub reaches
  the proxy that holds a session's request bodies for
  `GET /api/v1/sessions/{id}/context-breakdown` ([Context
  Breakdown](#context-breakdown)): the proxy keeps no inbound channel from the
  hub and polls the hub, as it already posts usage to it. The hub lists only the
  asks for sessions the proxy's organization owns, after the caller's
  authorization has passed on the hub; each ask is handed to one poller and
  expires at its `deadline_ms`. A token without the scope is `403`.
- `POST /api/v1/llm-proxy/context-requests/{id}` (the same token) → `200`.
  Body `{ "result": ContextBreakdown }` or `{ "error": { "code", "reason"?,
"latest_request_id"? } }` (at most 256 KiB, unknown fields refused; `code` one
  of `request_superseded`, `body_unavailable` (with its `reason`),
  `unparseable_body` and `holder_error` of the Context Breakdown table, which
  the hub relays with that table's status). The hub
  validates the answer (it names the asked session, fits the schema and the
  size) and hands it to the waiting caller without storing it. `404`: the ask is
  unknown, expired, answered, or another organization's; `400`: a malformed
  body. At most one ask is outstanding per session, 4 per owner and 256 per
  organization; past those the caller's ask is `429`. The hub keeps nothing of an
  ask or an answer past its delivery, and writes neither to a log
  ([LLM-Request-Capture.md LRC-REQ4](../LLM-Request-Capture.md#lrc-req4)).

#### Account Limits

The account limits dashboard's routes
([Account-Limits-Dashboard.md](../Account-Limits-Dashboard.md) § REST API,
milestone AL3) live under `/api/v1/account-limits`, on the daemon and the open
server (not the real-hosted branch, whose posture classifies the tables as
unserved). They are an SDS5 **data endpoint** of the `account-limits` source
([Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md) § Daemon
authentication as implemented (SDS5)): a single-user daemon accepts the GUI
token (`AhUiToken`), the WebUI's `ah_ui_session` cookie (`GET`; the refresh `POST`s below under their rule), a validated
REST credential, or a session capability token whose grant lists
`account-limits` (no grant does by default); anything else is `401`
`data-auth-required`, and a session token without the grant `403`
`data-source-not-granted`. Every query is scoped to the caller's
organization. No response field can carry a token, cookie or seed. Contract
types: `ah_rest_api_contract::account_limits`; TypeScript mirror and
`listAccountLimits` / `subscribeAccountLimits` in `js-libs/rest-client`.

Approved by the operator on 2026-11-21 (EWS10, two optional members, both additive): the account entry of
`GET /api/v1/account-limits` and of `GET /api/v1/account-limits/{account_id}` may carry
`latest_binding: {reason, reset_ordering_decided, at_ms}`, and the batch of
`POST /api/v1/account-limits/observations:batch` may carry `bindings: [{account_id, reason,
reset_ordering_decided, at_ms}]`, accepted only with a proxy service token (`account-limits:write`; from
any other sender the batch is refused `403` and stores nothing), at most one element per account (a batch
naming one account twice is refused `400` and stores nothing) and at most 500 elements per batch
(`ACCOUNT_LIMIT_BINDINGS_MAX_BATCH`; a larger batch is refused `400`), the newest `at_ms` winning against
the stored row (an equal `at_ms` changes nothing); the acknowledgement's `accepted` names `bindings` once they
are stored. Both are omitted when empty, so older hubs and clients ignore them. See [Account-Limits-Dashboard.md](../Account-Limits-Dashboard.md) § Push and § REST API.

Milestones AL39 (✓) and AL40 (✓), operator decision of 2026-10-30
([Account-Limits-Dashboard.md § Hub as the source of truth](../Account-Limits-Dashboard.md#hub-as-the-source-of-truth)):
the open server a device's `credentials.account-limits.sync-server` names is
the **hub**, and every display surface reads the fleet view from it. ✓ AL40:
the list, the one-account answer, the history answer and the SSE `snapshot`
carry an optional `view` object (`AccountLimitsView`: `origin` `hub`,
`local_fallback`, `local` or `local_only`; `hub`, the hub's catalog name;
`as_of_ms`, the hub's time or the local copy's last merge, `null` when it
never merged; `hub_unreachable_since_ms`; `reason` from a fixed vocabulary;
`scope` `fleet` or `own_device`), and the stream sends `view` (the object;
a fresh `snapshot` follows) whenever it changes. A server that relays to no
hub marks its own answers `{origin: hub, as_of_ms}`. A device daemon answers
the four reads through its relay to the hub, with its own catalog credential
(never the caller's), the route's query validated and re-encoded, the hub's
answer decoded and refused above 8 MiB; when the hub cannot be read, its
local copy marked `local_fallback`; without a hub, its store marked
`local_only`. `?view=local` asks a daemon for its local copy (marked
`local`, never forwarded); any other `view` is `400`. An account id that is empty, `.` or `..` is `404`, and a request whose path would exceed 4 KiB is `400`, without asking the hub, so no caller can make it fail. The daemon keeps at most 32 distinct upstream streams (one per distinct query); a stream with yet another query is `429`. After a manual refresh,
a daemon with a hub sends `refresh_pushed` (`AccountLimitsRefreshPushed`:
`{refresh_id, account_id, acked, now_ms}`) once the hub acknowledged the
refresh's rows (`acked: true`) or the push failed (`false`). Details:
[Account-Limits-Dashboard.md § As implemented (AL40)](../Account-Limits-Dashboard.md#as-implemented-al40). ✓ AL39: the batch route takes the
optional `facts`, `roster` and `device_status` members (below), the hub's list
then names every device's credential facts, collector state and refreshes
(with `device_id`) and lists the union of the devices' rosters, and its stream
adds `device_status_updated` (`{device_id, accounts, now_ms}`).

- `GET /api/v1/account-limits[?provider=…][&agent=…][&sort=availability|provider][&changed_since=<ms>]`
  → `200` `{ "now_ms", "accounts": [AccountLimits] }`. The accounts are the
  daemon's credential registry (only names and agents are read) joined with
  every account that has a stored window, credential fact or collector row; a
  registry account with nothing stored is listed with no windows and
  availability `unknown`/`no_source`. Each account carries `account_id`
  (`<agent>:<name>`), `agent`, `name`, `limit_provider`, `plan_tier`,
  `signed_in`, `availability {state, available_at_ms, reason, stale}`,
  `windows [...]`, `credentials [...]` (one per device), `collectors [...]` and
  `no_limit_source` (the provider exposes no limits, for example a Gemini API
  key). From milestone AL27 an account whose provider reported bankable
  resets also carries `reset_credits {available_count, next_available_at_ms,
window, observed_at_ms, freshness, source, device_id, confirmed}` (omitted
  otherwise; 0 is served): Codex's banked count, or Claude's usable-now
  count and next availability (`confirmed: false`), derived from the
  account's `credits` / `reset_credits` window, which stays in `windows`.
  From milestone AL28 every account also carries `pacing {state, score,
used_fraction, expected_fraction, depleted_window, nearest_reset_at_ms}`:
  the 5-hour underutilization score and its inputs at `now_ms` (`state` is
  `paced`, `unknown` or `depleted`; `score` is `null` unless `paced`, since
  JSON has no infinity), and a registry account `created_at_ms` (when it was
  added to the registry; omitted for an account known only from stored rows).
  Both are optional on the wire (a server before AL28 omits them) and are in
  the list, the one-account route and the SSE `snapshot`
  ([Account-Limits-Dashboard.md § Pacing and the underutilization score](../Account-Limits-Dashboard.md#pacing-and-the-underutilization-score),
  [§ REST API](../Account-Limits-Dashboard.md#rest-api)). From milestone
  AL44 every account also carries `limit_eta {rolling_5h?: {state, at_ms},
weekly?: {state, at_ms}}`: when each account-wide window runs out at the
  current burn rate (`state` is `exhausts_at`, `not_before_reset`, `limited`,
  `idle` or `unknown`; `at_ms` is the projected exhaustion of `exhausts_at`
  and the reset of `limited`, else `null`; a window the account does not
  report is left out), computed beside `pacing` from the same inputs and
  optional on the wire in the same way
  ([Account-Limits-Dashboard.md § Pacing and the underutilization score](../Account-Limits-Dashboard.md#pacing-and-the-underutilization-score),
  "The ETA to a limit"). Every account also carries `runway {rolling_5h?:
{state, at_ms, rate_pct_per_hour}, weekly?: {…}, binding}` (AL-REQ13): how
  long until each account-wide window needs rotating at the rate the whole
  fleet is using it now. `rate_pct_per_hour` is the fleet's burn rate of the
  window over the last 30 minutes (percentage points of the window per hour,
  `0` for `idle`, `null` while `unknown`), read from every device's merged
  observations (`account_limit_observations`); `state` and `at_ms` read as
  the ETA's; `binding` is `rolling_5h` or `weekly`, the window with the
  earliest `exhausts_at`, else `null`. The server computes it
  (`ah_account_limits::runways_with`) and clients render what is served, with
  no rate rule of their own; it is optional on the wire and is in the list,
  the one-account route and the SSE `snapshot`
  ([Account-Limits-Dashboard.md § Runway](../Account-Limits-Dashboard.md#al-req13)).
  From milestone AL48 an `anthropic` account also
  carries `five_hour_limit {state, reason?, verified, evidence?}` (`state` is
  `present`, `absent` or `unknown`) and `plan {tier, label, raw_tier?}`
  (`tier` is `pro`, `max`, `ultra` or `unknown`), both optional on the wire
  and also on the SSE `window_updated` (`five_hour_limit`). When the state is
  `absent`, the superseded `rolling_5h` window is left out of `windows`, and
  `pacing` (`basis: "weekly"`) and `limit_eta` are computed on the weekly
  window alone
  ([Account-Limits-Dashboard.md § Accounts with no 5-hour limit](../Account-Limits-Dashboard.md#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)).
  Freshness (`held`,
  `rolled_over`, `fresh`, `stale`) and availability are computed at `now_ms`; a `rolled_over` window is served as surfaces show
  it, `used_percent` the presumed 0 and `status` `unknown`. `sort=availability`
  (the default) is the spec's four-group order. `sort=provider` groups by
  limit provider id and, within one, lists the weekly-depleted accounts by
  their weekly reset, then the 5h-depleted ones by their 5-hour reset, then
  the rest by weekly remaining share, most first (milestone AL45; before it,
  by account id;
  [Account-Limits-Dashboard.md § Pacing and the underutilization score](../Account-Limits-Dashboard.md#pacing-and-the-underutilization-score),
  "The other orders"). `changed_since` keeps the
  accounts with a row written after it. An unknown `sort` is `400`; other
  query fields are ignored. An unreadable registry is `503`.
- `GET /api/v1/account-limits/{account_id}` → `200` one `AccountLimits`;
  `account_id` is percent-encoded (`claude%3Awork-a`). `404` when neither the
  registry nor the store knows it (on a relaying daemon, the hub's `404`, with
  the `detail` `no such account`, is passed on rather than replaced by the
  local copy).
- `GET /api/v1/account-limits/events[?provider=…][&agent=…][&sort=…]` → SSE. The
  first event is `snapshot` (the list), then `window_updated`
  (`{account_id, availability, window, now_ms}`) for each window that changed or
  appeared, and `credentials_updated`
  (`{account_id, signed_in, plan_tier, availability, credentials, now_ms}`) for
  each account whose facts changed; a `: keep-alive` comment every 15 s. The
  proxy writes from its own process, so the stream learns of changes from an
  in-process broadcast and from a watcher of SQLite's `PRAGMA data_version`
  (PostgreSQL: a digest of the tables' row versions), polled once a
  second while anyone subscribes; a write appears within about a second.
- `POST /api/v1/account-limits/observations:batch` (milestone AL15) → `200`
  `{ "acked_through_seq", "clock_skew_ms" }`, sent only after the whole batch
  is committed in one transaction. Body `AccountLimitObservationsBatch`
  `{ "sent_at_ms", "observations": [...] }`, at most 500, in strictly
  increasing `local_seq` order (else `400`); each element is a window
  observation (`observation_id`, `local_seq`, `account_id`, `agent`,
  `limit_provider`, `window_kind`, `scope`, `label`?, `used_percent`?,
  `used`?, `limit_value`?, `unit`?, `status`, `reset_at_ms`?,
  `window_seconds`?, `observed_at_raw_ms`, `reset_basis`, `source`,
  `source_detail`?) and carries no `device_id`: the device comes from the
  credential. A replayed `observation_id` is stored once and acknowledged
  alike. It is a write, so its admission differs from the reads': a session
  capability token (on the daemon, also through the token-only session
  listener) needs no grant but may write only the accounts its session's
  ledger shows (the row's `associated_account` and lineage and its
  `SessionAccountSwitched` events) and the accounts its `limit_accounts`
  claim names (the limit-ingest token of a sandboxed capture wrapper, whose
  session the daemon may hold no row for; it is `401` once its launch has
  ended); its observations are the daemon's own device's, with no skew
  correction. A proxy service token
  (`Bearer ahps_…`) needs the `account-limits:write` scope and writes as
  device `proxy:<token id>`, its clock skew estimated per batch
  (`received_at - sent_at_ms`, smoothed) and applied when above 2 s. A GUI
  token, the WebUI cookie or an SDK token is `403`; another REST credential
  is `403` `device_identity_required` until a REST credential names an
  enrolled device (AL16); a write for an account outside the ledger is `403`
  and stores nothing of the batch.

  From milestone AL39 the body may also carry `facts` (at most 500
  `AccountCredentialFactsUpload` rows: the credential facts fields without
  `device_id`, with `account_id` and `observation_id`), `roster`
  (`{accounts: [{account_id, agent, name, created_at_ms?}]}`, at most 2000)
  and `device_status` (`{collectors, refreshing, last_refresh}`, each entry
  naming its `account_id`), and the answer gains `accepted`, the members
  stored (omitted for a batch that carried none). They are stored under the
  credential's device in the batch's transaction: facts by the facts' merge
  key (a replay is a no-op), the roster and the status each replacing the
  device's previous one. Only a credential bound to a device (a named key with
  its `X-AH-Device-Id`) pushes them; a proxy service token's or a session
  token's batch carrying any is `403` and stores nothing, its windows
  neither. An enrolled executor's QUIC report may carry `facts` (stored under
  `executor:<executor id>`) but neither a roster nor a status (`bad_request`).

- `POST /api/v1/account-limits/{account_id}/refresh` (milestone AL11) → a
  manual refresh of one account on the daemon's account limits refresh
  scheduler, whether or not `credentials.account-limits.refresh-enabled` is
  on. Optional body `AccountLimitsRefreshRequest` `{ "collectors"?: [id],
"allow_browser"?: bool }` (empty is `{}`; `allow_browser` is reserved until
  AL13). `202` `{ "refresh_id", "accounts": [account_id] }`: the provider
  call runs in the background, and the event stream carries
  `refresh_started` (`{refresh_id, account_id, now_ms}`) and
  `refresh_finished` (`{refresh_id, account_id, outcome, collector?,
windows, until_ms?, detail?, now_ms}`; `outcome` is `ok` or why no reading
  was made). A POST for an account whose refresh is still running answers
  that refresh's id. `409` `{ "reason", "until_ms", "detail"? }` when
  nothing is called: `backoff` and `host_cap` (with `until_ms`),
  `signed_out`/`invalid` (stopped until the credential changes),
  `no_collector` (no collector supports the account), `credential_unavailable`
  (`detail` `credential_encrypted`, `credential_missing`, …). `404` for an
  account not in the registry; `503` on a server, which runs no scheduler.
  The refresh walks the account's fallback chain (AL26: the usage API, the
  browser page, the agent screen, then the setup-token probe): a path that
  failed or could not serve passes it to the next, and `refresh_finished`
  names the path that ended it. After it, `refresh_recorded`
  (`{account_id, last_refresh, last_fallback?, now_ms}`) carries the
  account's refresh record, which the list, the one-account route and the
  `snapshot` also serve as `last_refresh` and `last_fallback`
  (Account-Limits-Dashboard.md § "The fallback chain of an active refresh").
- `POST /api/v1/account-limits/refresh` (AL11) → the same for every registry
  account, under the same pacing: always `202` `{ "refresh_id", "accounts",
"skipped": [{account_id, reason, until_ms?, detail?}] }`. From AL44 an
  accepted account that the per-host cap defers at run time waits for a slot
  (up to two waits of at most a minute each) instead of ending `host_cap` at
  once, so every account the `202` lists is refreshed unless its own
  refresh fails
  ([Account-Limits-Dashboard.md § Refresh scheduler](../Account-Limits-Dashboard.md#refresh-scheduler)).

  Both refresh routes are data endpoints of the `account-limits` source. The
  WebUI cookie is accepted on them only with `Sec-Fetch-Site: same-origin`
  and `X-AH-Requested-With: webui` (Account-Limits-Dashboard.md § Open
  Questions 1, Option A, behind `OPEN_QUESTION_1_WEBUI_COOKIE_ON_REFRESH_POSTS`);
  the GUI token needs neither. `refreshAccountLimits` in `js-libs/rest-client`
  sends the header.

##### Plan worth

`GET /api/v1/account-limits/plan-worth` (AL-REQ12, milestones M6 and M6b of the status-row plan)
→ `200` `{ "now_ms", "rows": [PlanWorthRow] }` (`ah_rest_api_contract::PlanWorthList`; snake_case
fields): one row per account, model class and speed mode that the plan-cost oracle prices
([Credentials-Management.md § Plan cost](../Credentials-Management.md#mas-plan-cost)), a data
endpoint of the `account-limits` source like the routes above. A row is
`{ account_id, account_name, provider, plan, assumed_tier, mapping_source, model_class, mode, window,
plan_price_usd_month, k_usd, k_interval_90_usd: [low, high], state, unrescaled, prior_derived,
observations, worth_month_usd, worth_per_dollar }`: `state` is `prior`, `blended` or `measured`;
`unrescaled` is true on a `prior` row whose prior is not rescaled to the account's cache mix (no meter
weights are recorded for its provider's window, its prior row has no cache share, or the account was
served no request of the series; [Credentials-Management.md § Plan cost](../Credentials-Management.md#mas-plan-cost),
"Mix rescale"); `assumed_tier` marks a plan-tier mapping the operator has not confirmed;
`prior_derived` a prior derived from another series' row by the priors' `[weights]`;
`worth_per_dollar` is `null` for a plan priced at 0. An account whose plan tier is unpriced has no
row. The server computes the listing from its own store and keeps each organization's for five
minutes: a request within them gets the kept listing, a later one waits for a new computation. The
usage summary prices subscription requests with the kept listing and never waits
([Session Usage Summary](#session-usage-summary)). `account_name` (the account's registry name, by which
a usage record may name it), `provider`, `mapping_source`, `mode`, `unrescaled` and `prior_derived` are
M6b's: a client reads a server that predates them with `""`, `""`, `""`, `standard`, `false` and
`false`.

### Authentication Examples

- API Key: `Authorization: ApiKey <token>`
- OIDC/JWT: `Authorization: Bearer <jwt>`: the scheme word `Bearer` in any case, one space and the
  token, which holds no whitespace. The server validates a Bearer credential, and reads what it
  names, by this one rule; any other `Bearer` header is refused with `401`.
- Every credential the server reads from `Authorization` (`Bearer`, `ApiKey`, `AhSdkToken`) is one
  scheme word, exactly one space and the credential, which is not empty and holds no whitespace.
  The scheme word `Bearer` is read in any case; `ApiKey` and `AhSdkToken` are written exactly so.
  On a server that requires authentication, a repeated scheme word (`Bearer Bearer <jwt>`) or two
  spaces is refused with `401`.

### Rate Limiting and Quotas

- Configurable per tenant/project/user; `429` responses include `Retry-After`.

### Observability

- Metrics: per‑session counts, durations, success rates.
- `GET /api/v1/metrics/tokens[?scope=local|fleet]` streams tray-icon
  token/activity frames as SSE. It returns `501 Not Implemented` when the daemon
  has not configured tray metrics.

  `scope` defaults to `local` — the sessions this server process owns. A server
  that holds a fleet (the hosted control plane, or any `ah server` with enrolled
  executors) also accepts `scope=fleet`, which rolls up **every session the
  authenticated principal is running across every executor in their fleet**.
  The rollup is computed on the server, which already receives each executor's
  session and token streams; clients MUST NOT aggregate it themselves, because
  a session reachable through more than one path would be double-counted.

  Frames extend the `TrayActivity` shape defined in
  [Agent-Harbor-GUI.md](../Agent-Harbor-GUI.md) §_Data source_ with `scope`, an
  optional `degraded` flag, and an optional `executors` array giving the
  per-machine breakdown (`deviceName`, `activeAgents`, `tokensPerSec`,
  `online`). The additions are additive: a client that knows only the original
  four fields reads a fleet frame correctly.

  The **per-user daemon** is both a consumer and a producer of this endpoint:
  when a platform session exists it subscribes upstream with `scope=fleet` and
  re-publishes the frames on its own local `/api/v1/metrics/tokens`, falling
  back to local aggregation with `degraded: true` if the upstream drops. The
  Electron tray therefore subscribes to exactly one stream — the local one —
  in every configuration. See
  [Auto-Daemonization.md](../Auto-Daemonization.md) §_Local scope vs. fleet
  scope_.

  A `scope=fleet` request against a server with no fleet returns the same shape
  with `scope: "local"`, not an error: asking a single-host server about its
  fleet is a reasonable question with a truthful one-machine answer.

- ☐ Proposed 2026-11-24: `GET /api/v1/metrics/tokens/history?from=&to=&step=&scope=`
  returns the activity frames' three numbers sampled every 15 s for the last
  24 h, so the WebUI fleet pulse strip and the tray popup draw the hour before
  they opened. Shape and rules:
  [Fleet-Balance/Fleet-Summary.md → Data sources and gaps](../Fleet-Balance/Fleet-Summary.md#data-sources-and-gaps)
  (G1). Not implemented: a client treats `404` as "no history".

- **Fleet balance** (approved 2026-11-26 with
  [Balance-Model.md → Interfaces](../Fleet-Balance/Balance-Model.md#interfaces);
  FBAL-M3 of `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`).
  `GET /api/v1/fleet/balance[?detail=accounts,executors]` returns the caller's
  organization's current balance snapshot
  ([schema](../Schemas/fleet-balance-snapshot.v1.schema.json)); `detail` adds
  the per-account and per-executor arrays, and an unknown or repeated `detail`
  value is `400` (`.../errors/fleet-balance/invalid-detail`).
  `GET /api/v1/fleet/events` is the fleet event stream (Server-Sent Events). It
  sends the current snapshot as a `balance` event on connect, then a `balance`
  event on every state change and at most once per sample interval
  (`sample_interval_seconds`) otherwise; a snapshot held back by the interval
  is sent when the interval ends, so a client converges on the current one.
  What counts as a state change is defined in
  [Balance-Model.md → Interfaces](../Fleet-Balance/Balance-Model.md#interfaces).
  The event's data is one snapshot without the detail arrays.
  - A server that does not compute the balance answers both routes with `501`
    (`.../errors/fleet-balance/not-computed`), which clients show as
    unavailable; one that does answers the snapshot route with `501` until its
    first snapshot, while the stream stays open and sends it when computed.
  - Visibility follows `ah executor list`
    ([Fleet-Capacity.md → Surfaces](../Fleet-Capacity.md#surfaces)): a caller
    who may not see the organization's fleet gets `403` with a problem
    document of type
    `https://docs.agent-harbor.com/errors/fleet-balance/forbidden` that names
    no executor, on both routes.
  - Both routes are **data endpoints** of the `account-limits` source
    (SDS-REQ5, decided 2026-12-06 by agent-upgrades), authenticated as the
    [Account Limits](#account-limits) routes are: a single-user daemon serves
    them to its UI credentials, a REST credential or a session token granted
    `account-limits`, answers a session token without that grant with `403`
    `data-source-not-granted`, and anything else with `401`
    `data-auth-required`.
  - The tray tags its requests on these routes as tray traffic, so they do not
    hold the daemon awake
    ([Auto-Daemonization.md](../Auto-Daemonization.md)).

- **Fleet capacity** (☐ proposed with FM8 of
  `milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org`;
  approved by policy: design-principles.md § How Principles Are Used Across the
  Lifecycle (07d76dbe), principles council 2026-12-27, q-20261224T150116-05f9e7;
  [Fleet-Capacity.md → Surfaces](../Fleet-Capacity.md#surfaces); contract in
  `ah_rest_api_contract::fleet_capacity`).
  `GET /api/v1/fleet/capacity` returns `{"at", "executors": [...]}`, one row per
  executor of the caller's organization: `executor_id`, `verdict` (`room`, `ok`,
  `full`, `unknown`, `offline`), `cpu_source` (`headroom`, `load`), `full_causes`,
  `cores`, `cpu_headroom`, `busy_cores`, `cpu_pressure`, `io_pressure`,
  `memory_total_bytes`, `memory_available_bytes`, `disk_free_bytes` and
  `sessions`. Shares are between 0 and 1; a measure the executor did not report is
  `null`. `GET /api/v1/fleet/events` sends the same body as a `capacity` event
  when a verdict changes or an executor appears or disappears, except on the
  tray's stream. Authentication, visibility and `501` are the fleet balance's.

- **Fleet remedies** (☐ proposed with FBAL-M4 of
  `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`;
  [Remedies.md → REST](../Fleet-Balance/Remedies.md#rest); contract in
  `ah_rest_api_contract::fleet_remedies`).
  `GET /api/v1/fleet/remedies[?status=&kind=]` returns the caller's
  organization's remedies in rank order as `{"items": [...]}`, filtered by
  `status` and `kind`; an unknown, empty or repeated value is `400`
  (`.../errors/fleet-remedies/invalid-request`). With `status=offered` each
  item is the popup's projection, `{id, kind, action, pool, summary,
runs_inline, href}`, with no options and so never a price
  ([Remedies.md → Prices](../Fleet-Balance/Remedies.md#prices)); `href` is
  `null` until the remedy page is specified. Otherwise the items are the
  full records ([Remedies.md → The remedy record](../Fleet-Balance/Remedies.md#the-remedy-record)).
  `GET /api/v1/fleet/remedies/{id}` returns one record with its options,
  prices and evidence. `POST /api/v1/fleet/remedies/{id}/dismiss` with
  `{"snooze": "24h"}`, `{"rule": true}` or an empty body dismisses an
  offered remedy, or declines one in progress or waiting on a person, and
  snoozes the action for the pool (`fleet.balance.remedies.snooze`, default
  24 hours; a whole number of `s`, `m`, `h` or `d`, at most 365 days) or
  records the standing rule; it returns the record. An unknown id is `404`
  (`.../not-found`) and a step the lifecycle refuses is `409`
  (`.../conflict`). Each stored change is a `remedy` event on the fleet event
  stream, its data the record after the change.
  - _Choice 2026-12-17 (decided by agent-upgrades for FBAL-M5; ☐ not yet
    approved by the operator):_ `POST /api/v1/fleet/remedies/{id}/accept`
    with `{"option": N}` is served for an offered remedy that `runs_inline`
    (no money and no decision), at the remedy's resolved `autonomy`. The
    record goes `offered → accepted → in_progress` and the action runner is
    called ([Remedies.md → Lifecycle](../Fleet-Balance/Remedies.md#lifecycle),
    running an accepted action): at `execute` it carries the action out; at
    `prepare` it prepares the action and the record goes to
    `waiting_on_person`. The call returns the record. An inline remedy at
    `recommend` has nothing to run, and an option that does not run inline,
    such as a priced one (`spend.approve`), needs confirmation on the
    remedy's page: both are `409`
    (`.../errors/fleet-remedies/needs-confirmation`) with the remedy's `href`
    in the body, which is `null` until the remedy page is specified; serving
    the accepts that are not inline is a later milestone's. An
    `option` that is not one of the remedy's is `400`
    (`.../errors/fleet-remedies/invalid-request`), and a remedy that is not
    `offered` is `409` (`.../conflict`).
  - Visibility and authentication are the fleet balance's: a caller who may
    not see the organization's fleet gets the balance's `403`
    (`.../errors/fleet-balance/forbidden`), another organization's remedy
    reads as `404`, and the tree is a **data endpoint** of the
    `account-limits` source for every method.
  - _Choice 2026-12-17 (decided by agent-upgrades for FBAL-M5; ☐ not yet
    approved by the operator):_ accepting also needs the grants the action
    runs with, such as `task.create`
    ([Remedies.md → Autonomy](../Fleet-Balance/Remedies.md#autonomy)). A
    caller who sees the fleet but lacks one gets `403`
    (`.../errors/fleet-remedies/forbidden`) naming the grant. The fleet
    manager's principal accepts `execute`-level inline remedies within its
    own grants
    ([Remedies.md → Delivery](../Fleet-Balance/Remedies.md#delivery)).
  - Only the popup's read, `GET /api/v1/fleet/remedies?status=offered`, is
    tray traffic; one record (with prices) and the dismissal are not.

- **Fleet balance history** (☐ proposed with FBAL-M4 of
  `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`;
  [Balance-Model.md → Balance history](../Fleet-Balance/Balance-Model.md#balance-history);
  [schema](../Schemas/fleet-balance-history.v1.schema.json)).
  `GET /api/v1/fleet/balance/history?from=&to=&step=&pool=` returns
  `{"from", "to", "step_seconds", "pool", "samples": [...], "waste": [...]}`
  for the caller's organization:
  - `samples`: the pool's `compute`, `inference`, `backlog`, `operator`,
    `throughput`, `state`, `running`, `ready` and `waiting_on_operator`, one
    per step, oldest first. The server samples once per
    `fleet.balance.sample-interval`; `step` is a whole number and `s`, `m`,
    `h` or `d` (the WebUI asks for `60s`, `5m`, `1h` and `6h`). Samples are
    kept raw for 7 days, then as hourly rollups for `fleet.balance.retention`
    (400 days).
  - `waste`: `quota_expired` (the session-hours of quota a window's reset
    left unused, from the last reading before the reset: the unspent share
    over the window's burn prior, for the windows Loss-Metrics.md's
    rollover detector judges a loss; an upper bound on that loss, since
    windows that end while the account is suspended are not excluded yet),
    `backlog_starved` and `operator_bound` (hours), each with its
    `at` and `subject`, one hour-kind event per pool and UTC hour, and
    `operator_bound` with its `tag` (`present` or `away`). `executor_idle`
    and `away_unused` are not recorded yet (FBAL-M9, FBAL-M7).
  - A step longer than the sample interval aggregates its samples (each
    number the mean of the known values, `state` the most frequent); a
    shorter one returns the raw samples. `pool` defaults to `any`, one pool
    per response; `from` and `to` default to the last 24 hours. The choices
    are recorded in Balance-Model.md's Balance history (2026-12-11).
  - Visibility and authentication are the fleet balance's: the route is a
    read **data endpoint** of the `account-limits` source, and a caller who
    may not see the organization's fleet gets the balance's `403`. A
    malformed `from`, `to`, `step` or `pool`, `from` not before `to`, or
    more than 10 000 steps is `400`
    (`.../errors/fleet-balance/invalid-history-query`). A server that does not
    compute the balance answers `501`, as for the snapshot.

- Tracing: provision → run → delivery spans with session id.

### Versioning and Compatibility

- Semantic API versioning via URL prefix (`/api/v1`).
- OpenAPI spec served at `/api/v1/openapi.json`; `/openapi.json` is kept as a root-level compatibility alias.
- **Enum variants may be added within a version.** `SessionStatus` gained
  `finished` and `reclaimed` this way. Two consequences a client must plan for:
  - A client that enumerates the statuses it knows **must** treat an
    unrecognized one as non-terminal rather than as a fallback value. The
    guidance is asymmetric on purpose: a reader that keeps watching a session
    that has ended is merely patient, while a reader that maps an unknown
    status onto, say, `queued` reports a lifecycle position that is not
    happening. `ah_notification_routing::lifecycle_of_status` is the reference
    behaviour.
  - A client built against an older schema will **fail to deserialize** the new
    value rather than silently mis-render it, because `SessionStatus` is a
    closed serde enum. That is the intended failure mode — loud, at the
    boundary — and it is what the URL version exists to let a deployment
    schedule.
    Amended 2026-11-18 (operator, adopting the recommendation of
    § Hub/client version compatibility): within the supported window, a
    client reads an unknown value as unknown for that item instead
    (HCC-REQ3 rule 2).
- **No row migration accompanies an added status.** Every session recorded
  before `finished` and `reclaimed` existed used the outcome statuses, and those
  keep exactly their previous meaning; the new values describe states those rows
  were never in. Nothing in the ledger needs rewriting, and the `sessions.status`
  column carries no `CHECK` constraint to widen.

#### Hub/client version compatibility

The rules below cover every protocol that crosses between a server (the
fleet hub, `ah server`, the hosted control plane) and the processes that talk
to it: the CLI, the per-user daemon and its upstream links
([Auto-Daemonization.md § AHR streaming upstream](../Auto-Daemonization.md#ahr-streaming-upstream)),
session recorders and followers, the remote LLM proxy, the WebUI and the
executors ([Executor-Enrollment.md](../Executor-Enrollment.md)). They cover the
REST routes in this file, their SSE streams, the SSZ session-event uploads
([Session-Events.md § Wire compatibility of the SSZ union](../Session-Events.md#wire-compatibility-of-the-ssz-union))
and the executors' fleet protocol. "Client" below means any of those
processes; "server" means the side that answers it.

**Operator decision, 2026-11-18**, after the fleet hub moved to pin 22 while
its clients still ran pin 21:

> we need to be smart about hub/client compatibility anyway because we cannot
> guarantees that agent harbor users in the wild will use the latest agent
> harbor version

_Observed 2026-11-18:_ with the hub on pin 22 and the clients on pin 21, the
remote LLM proxy's usage posts timed out (about 10 s for each session lookup
on the hub), and session recorder wrappers on m4 kept reconnecting to the
hub's event stream with no pause, using 6 to 7 cores. Nothing told either side
that the other was a different build, and no test had run one build against
the other.

The decision is that a server and a client of different builds work together,
for the fleet and for users who do not run the latest release. HCC-REQ1 to
HCC-REQ6 turn it into requirements.

**Operator's answers, 2026-11-18** (relayed by agent-upgrades), on the
parameters this section first proposed:

> I think we need to go for at least 3 months of supporting users in the
> wild. We can drop the support for internal pins as soon as the entire fleet
> is upgraded and demonstrated to run stable for 3 days. […] Happy to take
> your recommendation on everything else.

So the window's length is the operator's own rule (HCC-REQ1), and every other
parameter below was the recommendation of agent-upgrades (pin-canary-spec),
adopted by the operator in the same answer; each is marked "Decided
(operator, 2026-11-18, adopting the recommendation)". The same answer makes
breaking-change tracking part of the release notes
([Versioning-Strategy.md § Release Manager](../Versioning-Strategy.md#release-manager))
and has the release channels publish what this section needs
([Packaging.md § Release Metadata](../Packaging.md#release-metadata)).

##### HCC-REQ1: A supported version window, in both directions

☐ Not met. Decided: servers and clients of different builds interoperate.

A server serves every client whose build is inside the supported window, and
a client works against every server inside the same window, whichever of the
two is newer. Outside the window each side refuses the other with a clear
message (HCC-REQ4); it never misbehaves silently.

**The window**, decided by the operator on 2026-11-18 (quoted above):

- **Users in the wild:** every release published in the previous 3 months,
  and never fewer than every patch release of the previous minor line. That
  is the minimum: a floor may stay further back, and advances only as
  HCC-REQ6 says.
- **Internal pins:** every fleet pin until the entire fleet runs a newer pin
  and has run stable on it for 3 days. "The entire fleet" is every host in a
  ring of [Live-Upgrades.md § Canary Rollout](../Live-Upgrades.md#canary-rollout),
  the hub among them, so a host that lags (eli-pc, a Mac awaiting automatic
  deployment) holds the older pin's support. "Stable for 3 days" is the
  promotion gate of that section holding on every fleet host and the hub
  for 72 consecutive hours (LU-REQ16). Once it has, support for the older
  pins may be dropped; it is not dropped by itself.

Decided (operator, 2026-11-18, adopting the recommendation): the window is
counted in **API revisions**, not in product versions, so that fleet pins
(a patch bump each, [Versioning-Strategy.md § Fleet Builds](../Versioning-Strategy.md#fleet-builds))
and releases share one measure:

- Every build declares `apiRevision`, an integer that grows by one whenever a
  build adds anything another build could observe on these protocols (a
  route, a field, an enum value, an SSE event type, an SSZ variant, a
  capability). A build that changes nothing visible keeps its predecessor's
  revision.
- Every build declares its window as two floors and a list:
  `minPinRevision`, the fleet floor; `minReleaseRevision`, the release floor;
  and `releasedRevisions`, the revisions of the releases at or above the
  release floor, generated at build time from the release tags. A peer is
  inside the window when its revision is at or above the fleet floor, or is
  one of `releasedRevisions`. The same window applies to a peer whether it is
  the build's client or its server.
- Because internal pins are newer than the latest release, the fleet floor is
  normally above the release floor: dropping internal pins refuses a build
  whose revision only internal pins carried, while every release in its
  3 months stays served.
- A build raises `minPinRevision` to the revision of pin N only when, at the
  build's cut, the rollout record shows the entire fleet on N or newer and
  the 3 days of LU-REQ16 passed; the actions repository's CI checks it from
  the record (Live-Upgrades.md § Pin files).

_Rationale:_ the operator's decision; pins are cut faster than every host can
follow, a release cannot be withdrawn from users who installed it, and an
internal pin needs support only while the fleet still runs it.

_Observed by:_ the compatibility matrix (HCC-REQ5) passes for the window's
edges on every pin and every release.

##### HCC-REQ2: Each side learns the other's version and capabilities

☐ Not met. Decided: be smart about compatibility, which needs each side to
know what the other is.

A client learns the server's build, revision and capabilities before it uses a
feature that not every server in the window has, and again after it
reconnects. A server learns each client's component, build and revision from
every request and every long-lived connection, and keeps them, so the operator
can see which builds are connected.

Decided (operator, 2026-11-18, adopting the recommendation), building on
what exists:

- **Server to client.** `GET /api/v1/version` (unauthenticated, § Health and
  Version) gains an additive `api` object:
  `{"revision": 23, "window": {"minPinRevision": 22, "minReleaseRevision": 17, "releasedRevisions": [17, 19, 21]}, "capabilities": ["sessions.direct.upgrade-marks", "proxy.usage.batch", ...]}`.
  Every response of a server also carries the header
  `AH-Api-Revision: <revision>`, so a client notices a server upgraded under
  it (the header changes) and reads `GET /api/v1/version` again without
  polling it. The executors' fleet handshake answers its `Hello` with the
  same object.
- **Client to server.** Every request carries
  `User-Agent: agent-harbor/<version> (<component>)`, where `<component>` is
  one of `cli`, `daemon`, `recorder`, `follower`, `llm-proxy`, `executor`,
  `webui`, and the header `AH-Api-Revision: <revision>`. The session
  registration's daemon identity
  ([Fleet-Observability.md FOBS-REQ5](../Fleet-Observability.md#fobs-req5-the-hub-knows-which-daemon-records-each-session))
  and the executor's `Hello{ executor_id, version, … }` gain the revision.
- **Capabilities** are names `<area>.<feature>`, as the executors' capability
  names are. A client uses a feature that not every server in the window has
  only when the server lists its capability. A capability is never removed
  while a client inside the window could rely on it.
- **What the server keeps.** The hub keeps, per connected client, its
  component, version, revision, address of origin (device id or credential
  prefix, never a secret, FOBS-REQ4) and last-seen time. It shows them in
  `GET /api/v1/direct-origins` and `ah hubs origins <NAME>`
  (Fleet-Observability.md § 4.3), extended from the machines that registered
  a session to every client component, and in a metric by component and
  revision. The canary gate (Live-Upgrades.md § Canary Rollout) and the
  floor decision (HCC-REQ6) read them.

_Rationale:_ today `GET /api/v1/version` and the registration's daemon
version are informational: no client reads the server's version to decide
anything, and the server's view of client versions covers the daemons of
registered sessions only.

_Proposed amendment 2026-11-30 (issue
`2026-11-29-builds-reporting-the-same-version-serve-different-api-routes-so-clients-cannot-tell-what-a-server-supports`):_

- **The first capabilities: the routes builds of one version differ by.**
  Builds that all report `0.6.16-dev` or `0.6.17-dev` were measured to differ
  in these routes and fields. A client probed for them and read a `404` as
  "not supported", which it cannot tell apart from "no such session" on a
  route that names one. `api.capabilities` lists each one that the server
  serves:

  | Capability                  | The server serves                                                                                |
  | --------------------------- | ------------------------------------------------------------------------------------------------ |
  | `inbox.list`                | `GET /api/v1/inbox`                                                                              |
  | `inbox.events`              | `GET /api/v1/inbox/events`, the inbox's change stream                                            |
  | `inbox.cursors`             | the inbox's server-side cursors (Next and Prev)                                                  |
  | `sessions.events.ids`       | an `id` on every frame of a session's event stream, live and in replay, and a resume after it    |
  | `sessions.events.fleet`     | a connected server's session events, relayed by the daemon on `GET /api/v1/sessions/{id}/events` |
  | `sessions.roster`           | the roster of active sessions                                                                    |
  | `session-lifecycle.host`    | the `host` field on lifecycle frames                                                             |
  | `session-lifecycle.display` | the display fields on lifecycle frames (`title`, `description`, `handle`, `branch`, `withheld`)  |
  | `session-lifecycle.fleet`   | the daemon's federated fleet on its own lifecycle feed                                           |

  A later change that adds an optional route or field to these areas adds
  its capability to this table in the same change.

- **A development build always names its revision.** `version` names a
  development build's source revision even when the build embeds no Git
  metadata, as a Nix build of a source tree without `.git` does. Such a
  build is given the revision it was built from: the flake's `self.rev`, or
  `self.dirtyShortRev` for a dirty tree. It reports
  `0.6.17-dev+<revision>`. A build that cannot learn its revision reports
  `0.6.17-dev+unknown`, never a bare `0.6.17-dev`. So two builds that
  report the same `version` were built from the same revision.

_Observed by:_ a client against a server without a capability does not call
the routes behind it; `ah hubs origins <NAME>` lists every connected client
with its build.

##### HCC-REQ3: Additive changes within the window, breaking changes only across it

☐ Not met. Decided: be smart about compatibility.

Within the window a change to these protocols is **additive**: an older peer
keeps working, unchanged, against the newer one. A change that is not
additive ships only as a new, additive alternative beside the old form, and
the old form is removed only once every floor inside the window is past it
(HCC-REQ6).

Decided (operator, 2026-11-18, adopting the recommendation): the
classification, per protocol.

| Change                                                                           | Additive?                                                                                                           |
| -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| New route, new SSE event type, new SSZ variant appended last                     | yes                                                                                                                 |
| New optional response field                                                      | yes; clients ignore fields they do not know                                                                         |
| New optional request field                                                       | yes, but a client sends it only to a server that lists the capability, because several routes refuse unknown fields |
| New enum value in a response                                                     | yes, given the client rule below                                                                                    |
| New required request field, or a field made required                             | no                                                                                                                  |
| Removing or renaming a route, field, enum value, SSE event type or capability    | no                                                                                                                  |
| Changing a field's type, unit or meaning; reusing a status code for another case | no                                                                                                                  |
| Changing a shipped SSZ variant's layout or index                                 | no (Session-Events.md rules 1 to 3 already forbid it)                                                               |
| A route answering an older client slower than that client's timeout              | no: the latency an older client relies on is part of the contract                                                   |
| A server answering a request with a refusal the older client does not handle     | no                                                                                                                  |

Clients follow three rules so that additive changes stay additive:

1. A client ignores response fields, SSE event types and capabilities it does
   not know.
2. A client reads an enum value it does not know as "unknown" for that one
   item, and keeps the rest of the response or stream. For a session status
   that is the existing rule (an unknown status is non-terminal). This
   replaces, for the window, the "fail to deserialize" consequence above:
   a closed enum that fails a whole list or stream on one new value breaks
   every older client in the wild at once. This amends the paragraph
   "Enum variants may be added within a version" above (operator,
   2026-11-18, adopting the recommendation).
3. A client treats a timeout or a `5xx` from a server as a failure to back off
   from (HCC-REQ4), never as a reason to retry at once.

_Rationale:_ the usage-post timeouts of 2026-11-18 broke an older client
without any change to a schema; a rule that covers only schemas would not have
caught them.

_Observed by:_ the matrix (HCC-REQ5), and a contract check that compares the
generated OpenAPI document of a candidate with the one of the window's oldest
build and fails on any non-additive difference.

##### HCC-REQ4: Against a peer it cannot fully serve, a side degrades or refuses clearly, and never spins

☐ Not met. Decided: be smart about compatibility; and, from the same message,
"ah in general should note have high CPU usage" (the alerts that watch it are
Fleet-Observability's, owned by observability-mgr).

- **Inside the window,** a client against an older server hides or disables
  each feature the server lacks and says why where the user would have used
  it (`the hub at <url> runs <version>; this needs <capability>`). Nothing
  else changes.
- **Outside the window,** the newer side refuses with one clear message
  naming both versions and what to upgrade. A server refuses a client below
  its floor with `426 Upgrade Required`, Problem+JSON type
  `…/errors/client-too-old`, carrying the server's `window` and its
  version. A client refuses a server below its own floor the same way on its
  side, before it sends anything else. Either refusal is logged once at WARN
  per connection and shown by `ah hubs status` as `incompatible`.
- **Never spin.** Every loop that reconnects to a server or repeats a request
  (SSE followers and recorder streams, the daemon's reverse stream and event
  uploads, the proxy's usage posts, account-limit sync, the executors'
  fleet link) waits between attempts with capped exponential back-off and
  jitter. A refusal, a decode failure, a timeout and a `5xx` all count as
  failures for the back-off; an `incompatible` peer is retried no more than
  every 10 minutes and at once only when either side's revision changes.

Decided (operator, 2026-11-18, adopting the recommendation): the back-off
starts at 1 s and caps at 60 s, the existing executor reconnect range
(dotfiles `docs/agent-harbor-deployment.md` § 7); a client process that is
only reconnecting uses on average under 2 % of one core over any minute.

_Rationale:_ the 6 to 7 cores of 2026-11-18 were reconnects with no pause; a
clear refusal is the only outcome a user in the wild can act on.

_Observed by:_ a client against a server that refuses it, one that answers
`5xx`, one that times out and one that closes every stream at once: each
logs the cause, backs off as above, and stays under the CPU bound (a test
that measures the client's CPU time over one minute).

##### HCC-REQ5: Every pin and every release is tested against the window's edges

☐ Not met. Decided: be smart about compatibility.

Before a pin is cut, and before a release, CI runs the previous build's
clients against the candidate's server and the candidate's clients against
the previous build's server, on the fleet end-to-end harness
(`tests/fleet-e2e/`), with real binaries of both builds.

Decided (operator, 2026-11-18, adopting the recommendation):

- **Builds.** The candidate C; P, the current stable pin (or, for a release,
  the previous release); F, the oldest release inside the window
  (HCC-REQ1); and, when the fleet floor is below P, the oldest pin the
  fleet window still covers.
  The old builds come from the binary cache at their pin's revision, so the
  matrix builds nothing old.
- **Pairs.** Server C with clients P and F; server P and server F with
  clients C. Four pairs per run, six with the oldest supported pin.
- **Scenario,** on each pair, against the scenario mock agent: a direct
  session launched, registered and followed over SSE; its events uploaded
  across a server restart; a session attached from another host; the remote
  LLM proxy posting usage for it; an executor enrolled and a session placed on
  it; account-limit sync. Each step's outcome is the newer side's expected
  degradation, never an error the user cannot act on.
- **Bounds checked on every pair:** no request slower than the older client's
  own timeout; reconnects per minute and client CPU under HCC-REQ4's bound;
  no `5xx` from the server.
- **Where it runs.** A `just test-hub-client-skew` recipe, run by
  `just test-pin-compatibility` (so it is part of cutting every pin, LU-REQ7)
  and by the release workflow. A failure blocks the pin or the release.

_Rationale:_ pin 22's breakage of pin 21's clients was visible only on the
live fleet; the existing per-pin check covers the daemon and its runners, not
the hub and its clients.

_Observed by:_ the recipe's report attached to each pin's lock message and
each release.

##### HCC-REQ6: Users in the wild are told before support for their version ends

☐ Not met. Decided: "we cannot guarantee that agent harbor users in the wild
will use the latest agent harbor version", and "at least 3 months of
supporting users in the wild".

A release floor moves only by a release that says so, after a notice period,
and a user whose client or server will fall outside the window learns it from
Agent Harbor itself before it happens. (The fleet floor follows the fleet's
own rule in HCC-REQ1 and needs no notice: only the fleet runs internal pins.)

Decided (operator, 2026-11-18, adopting the recommendation):

- The release floor advances only at a minor release, never at a patch
  release or a fleet pin, and only to a revision that every release
  published in the previous 3 months has reached (HCC-REQ1).
- The release that will advance it, and the one before it, say so in their
  release notes under "Breaking changes", with the revision and the release
  that the new floor equals. The release manager (Versioning-Strategy.md
  § Release Manager) writes those entries from the tracked breaking changes.
- The release channels publish the window of every release in its metadata
  (Packaging.md § Release Metadata), so a user's update tooling, and a user
  fleet's own canary rollout, see before installing that a release will
  refuse their other builds.
- A server lists, per client build, the clients it saw in the previous 30
  days (HCC-REQ2), so the operator of a server sees who a planned floor
  would refuse before releasing it.
- A client whose server announces (in `GET /api/v1/version`) a floor that
  will exclude it at the next minor release prints, at most once a day, one
  line naming the version to upgrade to.

_Rationale:_ a refusal the user learns of only when it happens leaves them
with a broken installation and no notice.

_Observed by:_ a release check that refuses a floor change without the notes
and the age condition.

### Deployment Topologies

- Single host: API + executor in one process.
- Scaled cluster: API behind LB; multiple executors with shared DB/queue; shared snapshot‑capable storage or local snapshots per host.

### Security Considerations

- Egress controls; per‑session network policies.
- Secret redaction in logs/events.

### Example: Minimal Task Creation

```bash
curl -X POST "$BASE/api/v1/tasks" \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "prompt": "Refactor build pipeline to reduce flakiness.",
    "repo": {"mode": "git", "url": "https://github.com/acme/storefront.git", "branch": "agent/refactor"},
    "runtime": {"type": "devcontainer"},
    "agents": [{"type": "claude", "version": "latest", "count": 1, "settings": {"model": "sonnet"}}],
    "output": {"format": "text", "flavor": "native", "nonInteractive": false}
  }'
```

### Alignment with CLI.md (current)

The CLI surface — its full command catalogue, flag conventions, and
output formats — is specified in [CLI.md](../CLI.md). This table
gives the REST mapping for the commands a CLI user can invoke
against a running server. Commands marked **planned** are documented
in CLI.md but are intentionally local-only, unsupported, or not wired to a
CLI command yet.

The following table is machine-readable and must match the table in CLI.md.
Commands marked `planned` are explicit non-implemented/local-only entries, not
claims that an endpoint exists.

<!-- CLI_REST_PARITY:BEGIN -->

| Status      | Endpoint                                                     | Command                                                                     | Notes                                                                                      |
| ----------- | ------------------------------------------------------------ | --------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| planned     | POST /api/v1/tasks                                           | ah task create --remote-server <URL>                                        | Direct CLI remote task creation is not wired in M18                                        |
| implemented | GET /api/v1/tasks/{id}                                       | ah task get <TASK_ID>                                                       | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/sessions                              | ah task sessions <TASK_ID>                                                  | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/pause                                | ah task pause <TASK_ID>                                                     | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/resume                               | ah task resume <TASK_ID>                                                    | -                                                                                          |
| implemented | POST /api/v1/tasks/{id}/stop                                 | ah task stop <TASK_ID>                                                      | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}                                    | ah task cancel <TASK_ID>                                                    | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/diff                                  | ah task diff <TASK_ID>                                                      | Deprecated task-level diff                                                                 |
| implemented | GET /api/v1/sessions                                         | ah session list                                                             | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}                                    | ah session show <SESSION_ID>                                                | Alias ah session get                                                                       |
| implemented | GET /api/v1/sessions/{id}/logs                               | ah session logs <SESSION_ID>                                                | Alias ah session tail                                                                      |
| implemented | POST /api/v1/sessions/{id}/prompt                            | ah session prompt <SESSION_ID> --message <TEXT>                             | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/pause                             | ah session pause <SESSION_ID>                                               | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/resume                            | ah session resume <SESSION_ID>                                              | Message injection is separate                                                              |
| implemented | POST /api/v1/sessions/{id}/stop                              | ah session stop <SESSION_ID>                                                | -                                                                                          |
| implemented | DELETE /api/v1/sessions/{id}                                 | ah session cancel <SESSION_ID>                                              | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files                              | ah session files <SESSION_ID>                                               | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/files/content/{path}               | ah session file <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff                               | ah session diff <SESSION_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/diff/{path}                        | ah session diff <SESSION_ID> <PATH>                                         | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/timeline                           | ah session timeline <SESSION_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/delivery-operations/{operation_id} | ah session delivery <SESSION_ID> <OPERATION_ID>                             | Read-back of a `manager.corrected` pointer                                                 |
| implemented | GET /api/v1/sessions/{id}/fs-snapshots                       | ah session snapshots <SESSION_ID>                                           | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/fs-snapshots                      | ah session snapshot <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/moments                           | ah session moment <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/seek                              | ah session seek <SESSION_ID>                                                | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/branch                            | ah session branch <SESSION_ID>                                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/session-branch                    | ah session branch-from-session <SESSION_ID>                                 | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/branches                           | ah session branches <SESSION_ID>                                            | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/summarize                         | ah session summarize <SESSION_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/sessions/{id}/recording                          | ah session recording <SESSION_ID>                                           | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/continuations                     | ah session resume <SESSION_ID> --agent <AGENT>                              | -                                                                                          |
| implemented | POST /api/v1/sessions/{id}/continuations/launch              | ah session resume <SESSION_ID> --agent <AGENT> --executor <EXECUTOR>        | -                                                                                          |
| implemented | POST /api/v1/native-sessions/resume                          | ah session resume --native <AGENT:NATIVE_ID> --executor <EXECUTOR>          | -                                                                                          |
| implemented | GET /api/v1/snapshots                                        | ah snapshot list                                                            | -                                                                                          |
| implemented | POST /api/v1/snapshots                                       | ah snapshot create                                                          | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}                                   | ah snapshot show <SNAPSHOT_ID>                                              | -                                                                                          |
| implemented | DELETE /api/v1/snapshots/{id}                                | ah snapshot delete <SNAPSHOT_ID>                                            | -                                                                                          |
| implemented | GET /api/v1/snapshots/{id}/diff                              | ah snapshot diff <SNAPSHOT_ID> <AGAINST>                                    | against is a query parameter                                                               |
| implemented | GET /api/v1/branches                                         | ah branch list                                                              | -                                                                                          |
| implemented | POST /api/v1/branches                                        | ah branch create --from-snapshot <SNAPSHOT_ID>                              | -                                                                                          |
| implemented | GET /api/v1/branches/{id}                                    | ah branch show <BRANCH_ID>                                                  | -                                                                                          |
| implemented | DELETE /api/v1/branches/{id}                                 | ah branch delete <BRANCH_ID>                                                | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/diff                               | ah branch diff <BRANCH_ID>                                                  | -                                                                                          |
| implemented | GET /api/v1/branches/{id}/files/{path}                       | ah branch file <BRANCH_ID> <PATH>                                           | -                                                                                          |
| planned     | PUT /api/v1/branches/{id}/files/{path}                       | ah branch file put <BRANCH_ID> <PATH>                                       | REST endpoint is implemented; CLI write command is not wired in M18                        |
| planned     | DELETE /api/v1/branches/{id}/files/{path}                    | ah branch file delete <BRANCH_ID> <PATH>                                    | REST endpoint is implemented; CLI delete command is not wired in M18                       |
| planned     | POST /api/v1/branches/{id}/directories/{path}                | ah branch mkdir <BRANCH_ID> <PATH>                                          | REST endpoint is implemented; CLI mkdir command is not wired in M18                        |
| planned     | POST /api/v1/branches/{id}/moves                             | ah branch mv <BRANCH_ID> <FROM> <TO>                                        | REST endpoint is implemented; CLI move command is not wired in M18                         |
| implemented | GET /api/v1/agentharborfs/blobs/{algorithm}/{hash}           | none                                                                        | CAS blob fetch; `algorithm=b3` supported                                                   |
| implemented | GET /api/v1/agentharborfs/branches/{id}/manifest             | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/manifest            | none                                                                        | Supports `prefix`, `limit`, `cursor`; ETag is manifest hash                                |
| implemented | GET /api/v1/agentharborfs/branches/{id}/ahr                  | none                                                                        | Exports branch head as snapshot-carrying AHR; supports `includeSnapshot`                   |
| implemented | GET /api/v1/agentharborfs/snapshots/{id}/ahr                 | none                                                                        | Exports snapshot as snapshot-carrying AHR; supports `includeSnapshot`                      |
| implemented | GET /api/v1/agentharborfs/branches/{id}/status               | none                                                                        | Local/import materialization, fetch progress, and import evidence                          |
| implemented | POST /api/v1/agentharborfs/imports                           | none                                                                        | Loopback `agent-harbor://fs/branch/{bid}?host=...` import; returns mount path              |
| implemented | POST /api/v1/agentharborfs/imports/ahr                       | ah agent record import <FILE.ahr>                                           | Imports AHR snapshot payload and returns mount path                                        |
| implemented | DELETE /api/v1/agentharborfs/imports/{id}                    | none                                                                        | Removes local import mount and releases CAS pins                                           |
| implemented | POST /api/v1/agentharborfs/branches/{id}/prefetch            | none                                                                        | Warms imported branch blobs with prefix/glob/limit filters                                 |
| implemented | GET /api/v1/tasks/{id}/feedback                              | ah feedback list --task <TASK_ID>                                           | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}                        | ah feedback show <FEEDBACK_ID> --task <TASK_ID>                             | -                                                                                          |
| implemented | PATCH /api/v1/tasks/{id}/feedback/{fid}/tags                 | ah feedback tag <FEEDBACK_ID> --task <TASK_ID> --add <TAG>                  | AFB-REQ8                                                                                   |
| implemented | PATCH /api/v1/sessions/{id}/feedback/{request}/tags          | ah inbox tag <ITEM_ID> --add <TAG>                                          | AFB-REQ8; resolves the item's session and requestId                                        |
| implemented | POST /api/v1/tasks/{id}/feedback/{fid}/respond               | ah feedback respond <FEEDBACK_ID> --task <TASK_ID>                          | -                                                                                          |
| partial     | POST /api/v1/sessions/{id}/feedback/{rid}/respond            | - (WebUI question card; AQA-REQ1)                                           | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}                     | ah feedback withdraw <FEEDBACK_ID> --task <TASK_ID>                         | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content                | ah feedback content list <FEEDBACK_ID> --task <TASK_ID>                     | -                                                                                          |
| implemented | GET /api/v1/tasks/{id}/feedback/{fid}/content/{path}         | ah feedback content get <FEEDBACK_ID> <PATH> --task <TASK_ID>               | -                                                                                          |
| implemented | PUT /api/v1/tasks/{id}/feedback/{fid}/content/{path}         | ah feedback content put <FEEDBACK_ID> <PATH> --task <TASK_ID> --file <FILE> | -                                                                                          |
| implemented | DELETE /api/v1/tasks/{id}/feedback/{fid}/content/{path}      | ah feedback content delete <FEEDBACK_ID> <PATH> --task <TASK_ID>            | -                                                                                          |
| implemented | GET /api/v1/manager/status                                   | ah manager status                                                           | -                                                                                          |
| planned     | POST /api/v1/manager/loop-decisions                          | none                                                                        | `--loop smart` decision point (FM4)                                                        |
| planned     | GET /api/v1/manager/loop-decisions/{id}                      | none                                                                        | Long-poll a loop decision (FM4)                                                            |
| implemented | GET /api/v1/manager/channels                                 | ah manager channels list                                                    | -                                                                                          |
| implemented | POST /api/v1/manager/channels                                | ah manager channels create --type <TYPE>                                    | -                                                                                          |
| implemented | GET /api/v1/manager/channels/{id}                            | ah manager channels show <CHANNEL_ID>                                       | -                                                                                          |
| implemented | PATCH /api/v1/manager/channels/{id}                          | ah manager channels update <CHANNEL_ID>                                     | -                                                                                          |
| implemented | DELETE /api/v1/manager/channels/{id}                         | ah manager channels delete <CHANNEL_ID>                                     | -                                                                                          |
| implemented | POST /api/v1/manager/channels/{id}/test                      | ah manager channels test <CHANNEL_ID>                                       | -                                                                                          |
| planned     | POST /api/v1/chat/start-tokens                               | ah manager join <NETWORK>                                                   | Mints private-chat start-token; body carries network; see External-Conversation-Routing.md |
| planned     | GET /api/v1/chat/bindings                                    | ah manager bindings list [--network <NETWORK>]                              | Lists current user's private-chat bindings across networks                                 |
| planned     | DELETE /api/v1/chat/bindings/{id}                            | ah manager bindings revoke <BINDING_ID>                                     | Revokes a private-chat binding                                                             |
| planned     | POST /api/v1/chat/room-tokens                                | ah manager rooms invite <NETWORK> --workspace <WS>                          | Mints group-binding token; body carries network + workspace                                |
| planned     | GET /api/v1/chat/rooms                                       | ah manager rooms list                                                       | Group-chat bindings index across networks                                                  |
| planned     | GET /api/v1/chat/rooms/{id}                                  | ah manager rooms show <ROOM_BINDING_ID>                                     | Group-chat binding detail                                                                  |
| planned     | DELETE /api/v1/chat/rooms/{id}                               | ah manager rooms revoke <ROOM_BINDING_ID>                                   | Group-chat binding revoke                                                                  |
| planned     | POST /api/v1/chat/{network}/webhook/{secret}                 | none                                                                        | Network → AH inbound delivery; secret resolves to a `manager_channels` row                 |
| implemented | GET /api/v1/manager/voice-descriptors                        | none                                                                        | REST metadata for future manager voice MCP/UI wiring                                       |
| implemented | GET /api/v1/sdk                                              | none                                                                        | TaskOrchestrationSDK capability discovery                                                  |
| implemented | POST /api/v1/tasks/{id}/sub-sessions                         | none                                                                        | TaskOrchestrationSDK task-scoped sub-session spawn                                         |
| implemented | GET /api/v1/tasks/{id}/loop-state                            | none                                                                        | TaskOrchestrationSDK loop-state read with ETag                                             |
| implemented | PUT /api/v1/tasks/{id}/loop-state                            | none                                                                        | TaskOrchestrationSDK loop-state write with If-Match                                        |
| implemented | POST /api/v1/tasks/{id}/milestones/append                    | none                                                                        | TaskOrchestrationSDK milestone append                                                      |
| implemented | GET /api/v1/tasks/{id}/memory/{filename}                     | none                                                                        | TaskOrchestrationSDK manager memory read                                                   |
| implemented | PUT /api/v1/tasks/{id}/memory/{filename}                     | none                                                                        | TaskOrchestrationSDK manager memory replace                                                |
| implemented | POST /api/v1/tasks/{id}/memory/{filename}/append             | none                                                                        | TaskOrchestrationSDK manager memory append                                                 |
| implemented | POST /api/v1/tasks/{id}/memory/search                        | none                                                                        | TaskOrchestrationSDK manager memory search                                                 |
| implemented | POST /api/v1/manager/notifications                           | none                                                                        | TaskOrchestrationSDK outbound notification                                                 |
| planned     | POST /api/v1/scheduled-tasks                                 | ah task --schedule <SPEC>                                                   | Creates a ScheduledTask record; see Scheduled-Tasks.md                                     |
| planned     | GET /api/v1/scheduled-tasks                                  | ah scheduled-task list                                                      | Tenant-scoped list                                                                         |
| planned     | GET /api/v1/scheduled-tasks/{id}                             | ah scheduled-task show <ID>                                                 | Includes next 5 fires                                                                      |
| planned     | PATCH /api/v1/scheduled-tasks/{id}                           | none                                                                        | Manager-agent tool only (no direct CLI update; use pause/resume/trigger)                   |
| planned     | DELETE /api/v1/scheduled-tasks/{id}                          | ah scheduled-task delete <ID>                                               | Soft delete (status=Disabled)                                                              |
| planned     | POST /api/v1/scheduled-tasks/{id}/pause                      | ah scheduled-task pause <ID>                                                | Sets paused=true; no further fires until resumed                                           |
| planned     | POST /api/v1/scheduled-tasks/{id}/resume                     | ah scheduled-task resume <ID>                                               | Does NOT catch up pause-window fires                                                       |
| planned     | POST /api/v1/scheduled-tasks/{id}/trigger                    | ah scheduled-task trigger <ID>                                              | Subject to concurrency_policy                                                              |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs                        | ah scheduled-task runs <ID>                                                 | Persistent run history                                                                     |
| planned     | GET /api/v1/scheduled-tasks/{id}/runs/{run_id}               | none                                                                        | Run detail (covered by `runs` list)                                                        |
| planned     | POST /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel       | ah scheduled-task cancel-run <ID> <RUN_ID>                                  | Cancels in-flight run                                                                      |
| planned     | POST /api/v1/scheduled-tasks/validate-schedule               | none                                                                        | WebUI / TUI preview hook; CLI translates natural-language hints via this endpoint          |
| planned     | GET /api/v1/scheduled-tasks/{id}/next-fires                  | none                                                                        | Surfaced inline by `ah scheduled-task show`                                                |
| planned     | none                                                         | ah session resume <SESSION_ID> --message <TEXT>                             | REST resume has no message body; use ah session prompt after resume                        |
| implemented | WS /api/v1/sessions/{id}/terminal                            | ah session attach <SESSION_ID>                                              | Cross-machine terminal attach; server mediates over the executor enrollment channel        |
| planned     | none                                                         | ah session run <SESSION_ID> <PROCESS>                                       | Local namespace process launch has no REST endpoint or CLI implementation in M18           |
| planned     | none                                                         | ah session diff --format split/html                                         | Current CLI prints server unified diffs only                                               |

<!-- CLI_REST_PARITY:END -->

Task-scoped commands:

- `POST /api/v1/tasks` is the REST creation endpoint (the response carries
  `task_id` and an array of `session_ids` the user can subscribe to). Direct
  `ah task create --remote-server <URL>` submission is not wired by M18; use
  HTTP `POST /api/v1/tasks` or a REST client until a future CLI milestone adds
  a direct command.
- `ah task get <TASK_ID>` → `GET /api/v1/tasks/{id}`.
- `ah task sessions <TASK_ID>` → `GET /api/v1/tasks/{id}/sessions`
  (the session DAG).
- `ah task milestones <TASK_ID>` → `GET /api/v1/tasks/{id}/milestones`.
- `ah task diff <TASK_ID>` → `GET /api/v1/tasks/{id}/diff` — **deprecated**;
  prefer `ah snapshot diff`, `ah branch diff`, or `ah session diff`.
- `ah task pause|resume|stop <TASK_ID>` → `POST /api/v1/tasks/{id}/{pause,resume,stop}`
  (fan-out to every actionable session in the task; see
  [§Task-level Pause / Resume / Stop](#task-level-pause--resume--stop)).
- `ah task cancel <TASK_ID>` → `DELETE /api/v1/tasks/{id}`.

Session-scoped commands (M18 implements the lifecycle / inspection subset; see CLI.md):

- `ah session list` → `GET /api/v1/sessions?task_id=...`.
- `ah session show <SESSION_ID>` (alias `get`) → `GET /api/v1/sessions/{id}`.
- `ah session tail <SESSION_ID>` (alias `logs`) → `GET /api/v1/sessions/{id}/logs`
  with `--follow` upgrading to `GET /api/v1/sessions/{id}/events` (SSE).
- `ah session prompt <SESSION_ID>` → `POST /api/v1/sessions/{id}/prompt`
  with body sourced from `--message`, `--message-file`, or stdin.
- `ah session pause|resume|stop <SESSION_ID>` (`stop` alias `cancel`) →
  `POST /api/v1/sessions/{id}/{pause,resume,stop}`.
- `ah session files <SESSION_ID>` → `GET /api/v1/sessions/{id}/files`
  (snapshot-backed file list implemented in M11; CLI command implemented in M18).
- `ah session diff <SESSION_ID> [PATH]` → `GET /api/v1/sessions/{id}/diff`
  for whole-session diffs or `GET /api/v1/sessions/{id}/diff/{path}` for a
  single file. Computes the diff between the session's starting and ending snapshots.
- `ah session timeline <SESSION_ID>` → `GET /api/v1/sessions/{id}/timeline`
- `ah session delivery <SESSION_ID> <OPERATION_ID>` → `GET /api/v1/sessions/{id}/delivery-operations/{operation_id}`
  (implemented in M12).
- `ah session branch <SESSION_ID> <MOMENT>` → `POST /api/v1/sessions/{id}/branch`
  (implemented M10) — forks a new session from a stable moment or snapshot in
  the source.
- `ah session snapshots <SESSION_ID>` → `GET /api/v1/sessions/{id}/fs-snapshots`
  (implemented in M12).
- `ah session run <SESSION_ID> <IDE>` → **local-only**, no REST. Emits
  an `agent-harbor://` deep link the local AH daemon resolves into an IDE launch
  (see [Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md)).
- `ah session attach <SESSION_ID>` → **local-only**, no REST. Attaches
  to the terminal multiplexer hosting the session.

Snapshot- and branch-scoped commands:

- `ah snapshot list [--branch <BRANCH_ID> | --session <SESSION_ID>]` →
  `GET /api/v1/snapshots` (REST endpoint implemented in M7; CLI command implemented in M18).
- `ah snapshot create --branch <BRANCH_ID>` → `POST /api/v1/snapshots`.
- `ah snapshot diff <A> <B>` → `GET /api/v1/snapshots/{a}/diff?against={b}`
  (REST endpoint implemented in M7; CLI command implemented in M18).
- `ah branch list [--task <TASK_ID>]` → `GET /api/v1/branches`.
- `ah branch create --from-snapshot <SNAPSHOT_ID>` → `POST /api/v1/branches`.
- `ah branch diff <BRANCH_ID>` → `GET /api/v1/branches/{id}/diff`.

Feedback commands (REST endpoints implemented in M17; CLI commands implemented in M18):

- `ah feedback list [--task <TASK_ID>]` → `GET /api/v1/tasks/{id}/feedback`.
- `ah feedback show <FEEDBACK_ID>` → `GET /api/v1/tasks/{id}/feedback/{fid}`.
- `ah feedback respond <FEEDBACK_ID> [--json <FILE>]` →
  `POST /api/v1/tasks/{id}/feedback/{fid}/respond`.
- `ah feedback content put|get|list|delete` →
  `PUT/GET/DELETE /api/v1/tasks/{id}/feedback/{fid}/content/{path}`
  (typically used by agents staging content from the CLI, not by humans).

Manager / channel commands:

- `ah manager status` → `GET /api/v1/manager/status`.
- `ah manager channels list|create|delete|test` →
  `GET/POST/DELETE/POST /api/v1/manager/channels[...]`.

Capability and infrastructure commands:

- `ah remote agents|runtimes|executors` → `GET /api/v1/agents`,
  `GET /api/v1/runtimes`, `GET /api/v1/executors`.
- `ah remote repos` → `GET /api/v1/repos`; `ah workspace list|show|enroll|register|unenroll`
  → `GET /api/v1/workspaces`, `GET /api/v1/workspaces/{id}`,
  `PUT|DELETE /api/v1/workspaces/{id}/enrollment`.
- `ah execution-profile preview|publish|revision` →
  `POST /api/v1/execution-profiles/preview`,
  `POST /api/v1/execution-profiles/{name}/publish`,
  `GET /api/v1/execution-profile-revisions/{revision}`.
- `ah remote starting-points list|show|delete` →
  `GET/DELETE /api/v1/starting-points[...]`.
- `ah agent followers list` → QUIC `SessionFollowers` stream for
  real-time membership; `GET /api/v1/sessions/{id}/info` for static
  snapshots.
- `ah agent sync-fence|followers run` → leader-executed over SSH; the
  server observes via QUIC and rebroadcasts on session SSE.

Local-only commands (no REST mapping):

- `ah session attach`, `ah session run <IDE>` — terminal multiplexer
  and IDE launch live on the user's machine.
- `ah onboard *` — workflow against the local daemon.

TaskOrchestrationSDK callers (the Manager Agent) talk to a narrower subset of
these endpoints; see [Task-Orchestration-SDK.md](../Task-Orchestration-SDK.md) for the SDK's
capability surface and the knobs it auto-fills.

**IDE / editor extensions.** VS Code, Emacs, and Vim/Neovim extensions
are daemon REST/SSE clients with their own dedicated endpoints — most
notably:

- `POST /api/v1/sessions/{id}/sandbox-retarget` — retired OS-level editor
  retarget endpoint. Current servers return `410 Gone` with migration guidance;
  editor clients use BranchFS provider operations plus `sandbox-diff`.
- `POST /api/v1/sessions/{id}/sandbox-diff?from=<branchId>&to=<branchId>` —
  branch-diff manifest for branch focus changes and provider refresh without a
  retarget attempt.
- `POST /api/v1/sessions/{id}/stash?editor_pid=<pid>&path=<path>` —
  store raw dirty-buffer bytes under
  `.ah/stash/<task-id>/<sanitized-basename>/<editor_pid>.buf`.
- `GET /api/v1/sessions/{id}/stash?editor_pid=<pid>&path=<path>` —
  retrieve the same raw bytes. The `editor_pid` is part of the lookup key, so
  one editor process cannot read another editor process's stashed buffer.
- `GET /api/v1/branches/{branchId}/files/{path}` plus the implemented BranchFS
  mutation endpoints under `/api/v1/branches/{branchId}` — file content and
  write/create/delete/rename operations for VS Code's `FileSystemProvider`,
  Emacs file-name handlers, and Vim/Neovim protocol buffers.
- The cross-machine sync family at `/api/v1/agentharborfs/*` — manifests, CAS
  blobs, prefetch, import lifecycle, share-URL issuance. See
  [AgentHarborFS/Cross-Machine-Branch-Sharing.md](../AgentHarborFS/Cross-Machine-Branch-Sharing.md)
  for the full specification.
- `GET /api/v1/editor/windows`, `PUT /api/v1/editor/windows/{id}`,
  `GET /api/v1/editor/windows/{id}/events`, and
  `POST /api/v1/editor/windows/{id}/focus` — editor window registration,
  listing, focus-event streaming, and focus requests for per-task editor
  routing.

The editor PRDs live at [Editor-Support/](../Editor-Support/) (VS Code,
Emacs, Vim/Neovim) and the implementation plan at
[Editor-Support/Editor-Support.milestones.org](../../milestones/Editor-Support/Editor-Support.milestones.org).

Sandbox-retarget request:

```json
{ "editor_pid": 4242, "current_branch_id": "ah1b-current" }
```

Retired sandbox-retarget response:

```json
{
  "type": "https://docs.example.com/errors/gone",
  "title": "Gone",
  "status": 410,
  "detail": "POST /api/v1/sessions/{id}/sandbox-retarget is retired. Use POST /api/v1/sessions/{id}/sandbox-diff for branch focus manifests and BranchFS provider mutation APIs for writable editor workflows."
}
```

Sandbox-diff response shape:

```json
{
  "from_branch": "ah1b-current",
  "to_branch": "ah1b-next",
  "retargeted": false,
  "retarget_status": "not-requested",
  "retarget_message": null,
  "changes": [
    { "path": "src/lex/tokenizer.rs", "kind": "modified" },
    { "path": "src/lex/peekable.rs", "kind": "added" },
    { "path": "src/lex/old.rs", "kind": "deleted" },
    { "path": "tests/fixtures", "kind": "tree-replaced" }
  ]
}
```

`sandbox-diff` always reports `retargeted: false` with
`retarget_status: "not-requested"`. Manifest entry
`kind` values are exactly `added`, `modified`, `deleted`, and
`tree-replaced`. Retarget status values are `not-requested`, `manifest-only`,
`blocked`, and `retargeted`.

SSE event taxonomy for sessions:

```json
{ "type": "status",  "status": "provisioning", "ts": "..." }
{ "type": "log",     "level": "info", "message": "Running tests...", "ts": "..." }
{ "type": "workspace", "status": "provisioning|ready|error", "mountPath": "...", "workingCopyMode": "overlay|snapshot|git_worktree|in_place", "provider": "agentharborfs|zfs|btrfs|git", "error": "...", "ts": "..." }
{ "type": "moment",  "snapshotId": "snap-01H...", "note": "post-fence", "ts": "..." }
{ "type": "delivery", "mode": "pr", "url": "https://github.com/.../pull/123", "ts": "..." }
{ "type": "fenceStarted",  "snapshotId": "snap-01H...", "ts": "..." }
{ "type": "fenceResult",   "snapshotId": "snap-01H...", "hosts": {"...": {"state": "consistent", "tookMs": 842}}, "ts": "..." }
{ "type": "hostStarted",   "host": "...", "ts": "..." }
{ "type": "hostLog",       "host": "...", "stream": "stdout", "message": "...", "ts": "..." }
{ "type": "hostExited",    "host": "...", "code": 0, "ts": "..." }
{ "type": "summary",       "passed": ["..."], "failed": ["..."], "ts": "..." }
```

### Implementation and Testing Plan

Planning and status tracking for this spec live in [Complete REST API plan](../../milestones/Complete-REST-API.milestones.org). That document defines milestones, success criteria, and a precise, automated test plan per specs/AGENTS.md.

#### Session Info (summary)

- `GET /api/v1/sessions/{id}/info`

Response `200 OK`:

```json
{
  "id": "01HVZ6K9T1...",
  "status": "running",
  "fleet": {
    "leader": "exec-linux-01",
    "followers": [
      { "name": "win-01", "os": "windows", "health": "ok" },
      { "name": "mac-01", "os": "macos", "health": "ok" }
    ]
  },
  "endpoints": { "events": "/api/v1/sessions/01HV.../events" },
  "executorId": "exec-linux-01"
}
```

Notes:

- Health reflects the server’s current view and recent QUIC/SSH checks.
- This is a read‑only summary used by UIs to render session topology.
- `executorId` (optional) names the enrolled executor the session runs on: the
  executor the server routes it to, by the same routing decision the terminal
  attach makes, else the executor its placement assigned it to (placement on a
  hub's enrolled executors records one before the session runs). It is absent
  for a server-resident or not yet placed session. The session lifecycle feed
  reports the same value as `executor`. `ah session attach --running
--executor <ID>` selects sessions by it ([CLI → session](../CLI/session.md#ah-session-attach)).

## Planned Changes: Workflow Operations, Revisions, and Triggers

☐ Extend the task-scoped SDK with durable operation lifecycle APIs and a
versioned graph node union, preserving existing task graph routes and clients.
Add workflow validation/publication/invocation and trigger ingestion/history,
pure preview, and explicit replay. Reuse authentication, task capabilities,
ETags, configuration mutation, and idempotency. Contracts are proposed in
[Graph Workflows](../Graph-Workflows.md#shared-operation-api) and
[Trigger Bindings](../Trigger-Bindings.md#cli-rest-and-webui).
