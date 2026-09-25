---
title: Forge & CI Provider Contracts
status: Draft (Experimental)
last_updated: 2026-07-17
---

# Forge & CI Provider Contracts

> **Experimental.** These interfaces are versioned (`forge.provider@1`,
> `ci.provider@1`) and unstable until the [Plugin
> Framework](Plugin-Framework.md) v1 stabilization milestone. Minor versions are
> additive and unknown fields are preserved; breaking changes are allowed while
> experimental.

## Summary

`forge.provider` and `ci.provider` are the first two **service interfaces** of
the [Plugin Framework](Plugin-Framework.md#services-and-composition). They let an
abstract, platform-agnostic aggregator plugin (e.g. `repo-stats`) obtain a
**normalized** view of a code forge and a CI system without containing any
GitHub/GitLab/Jenkins-specific code. Platform plugins (`github`, `gitlab`,
`ci-x`, …) each **provide** an implementation; the aggregator **consumes** them
through a host-brokered registry handle (`forges.detect(repo) → ForgeProvider[]`).

Per the framework's credential-ownership rule, the **provider plugin owns the
token, the network egress, and the webhook**; the consumer receives only
normalized data through the broker and never holds a secret. Adding a new forge
(Gitea, Bitbucket) or CI system is a new provider package and **no aggregator
change**.

The interfaces are defined here (initially owned by `repo-stats`); they are
candidates for promotion to host-level shared contracts once a second consumer
depends on them (see [Plugin
Framework](Plugin-Framework.md) open questions).

## Design principles

- **Common-denominator normalization.** Types capture what most forges/CI
  systems agree on. Anything optional is gated by a **capability flag**, and the
  consumer degrades gracefully when a capability is absent (no reviewer stats if
  `!reviews`, no per-file metrics if `!customMetrics`).
- **Pull queries + push events.** Historical/aggregate data is fetched with
  paginated, cursor-based queries; live changes arrive as a subscription. A
  provider that cannot push (`!events`) is polled through the same queries.
- **Incremental, resumable sync.** Every list query is paginated by an **opaque,
  durable `Cursor`** so repeated polls fetch only new data and survive a restart
  (this is the framework's `poll` capability with durable cursors).
- **Provider is per-repo; aggregation is the consumer's job.** A provider answers
  about one repo at a time; multi-repo/cross-project rollups belong to the
  aggregator.
- **Stable primitives.** Timestamps are UTC ISO-8601; ids are opaque strings;
  `UserRef.kind` distinguishes `human` from `bot` so reviewer stats can exclude
  automation.

### Wire mapping

Methods are brokered request/response over the Plugin Protocol
(`service/invoke` → `service/result`), executed in the **provider's** worker with
its network/secret capabilities. `subscribe` opens a brokered event subscription:
the provider emits events, the host routes them to the subscribed consumer. The
interfaces below are expressed in TypeScript (providers and consumers are
JS-hosted), but the contract is the serialized shape, not the language.

### Live event delivery (webhooks)

A provider with `capabilities.events` receives live changes as **signed inbound
webhooks**, not polling. The delivery path (F3), end to end:

1. **Verify + route (server).** A forge POSTs to `POST /extensions/{plugin}/webhook`.
   The server HMAC-SHA256-verifies the raw body and — the security-critical step —
   resolves the _single tenant_ whose webhook secret signed it, then forwards the
   raw payload + the forge event-type header (e.g. `X-GitHub-Event`) to the running
   plugin host, tagged for that tenant only.
2. **Tenant routing (per-`(tenant, plugin)` secret).** Each tenant that subscribes
   a plugin `P` to a forge configures its OWN webhook secret. The server verifies
   the inbound signature against every `(tenant, secret)` candidate for `P`; the
   tenant whose secret verifies is the delivery's sole target. Because HMAC is a
   keyed MAC, a payload signed with tenant A's secret verifies against A's secret
   alone — so a webhook can never fan to a tenant that did not subscribe, and an
   unverifiable one is rejected `401` before any tenant or host sees it. Should two
   tenants misconfigure the _same_ secret for `P`, a signed payload still routes to
   exactly one of them (the first candidate that verifies, deterministically), never
   to both — so this misconfiguration is an availability quirk (a webhook may land on
   the wrong single tenant), never a leak or a duplicate delivery.
3. **Normalize + emit (provider).** The host delivers the payload to the subscribed
   provider's worker; the provider normalizes it into `ForgeEvent`s and calls the
   `sink` registered by each matching `subscribe(repo, sink)`.
4. **Contribute (consumer).** The event crosses the host broker back to the
   subscribing consumer's `sink` — of that tenant only — which contributes to its
   surface (a panel frame, an inbox card). The broker binds a consumer only to
   providers of its own tenant, so the push path carries the same tenant isolation
   as the pull (`invokeService`) path.

**Status (F3 complete — all three providers LIVE).** Every X9c provider now
declares `events:true`, implements `subscribe`, and normalizes verified inbound
webhooks:

- `github` — `pull_request` (opened/closed/merged) + `pull_request_review`
  (submitted), `X-GitHub-Event`, into `ForgeEvent`.
- `gitlab` (Round 2) — **Merge Request Hook** (`object_kind:"merge_request"`;
  `open`/`reopen` → `pr.opened`, `merge` → `pr.merged`, `close` → `pr.closed`,
  `update` with a reviewers change → `pr.review_requested`, `approved` →
  `pr.review_submitted`) and **Note Hook** on a MergeRequest → `pr.review_submitted`
  (commented), `X-Gitlab-Event`. GitLab's very different webhook shapes
  (`object_attributes`, space-separated `… UTC` timestamps) collapse to the SAME
  frozen `ForgeEvent` as `github`.
- `github-actions` (Round 2) — `workflow_run` (`completed` → `run.completed`,
  `requested`/`in_progress` → `run.started`) and `workflow_job` (`completed` →
  `job.completed`), `X-GitHub-Event`, into the frozen `CiEvent`. The provider
  distinguishes CI events from forge events by its own plugin id in the webhook URL
  (`/extensions/github-actions/webhook`) and by only normalizing the `workflow_*`
  events; the same `X-GitHub-Event` header carries both.

The server's event-type forwarding is forge-agnostic — it extracts whichever of
`X-GitHub-Event` / `X-Gitlab-Event` / `X-AH-Plugin-Event` is present — and the host
broker + worker subscribe/emit path are provider-agnostic, so GitLab and
github-actions reuse the Round-1 mechanism unchanged. A real smoke test against the
live services needs credentials + a real repo webhook and is deferred; the
recorded-payload goldens pin each normalization deterministically instead.

## Common types

```ts
type Iso8601 = string; // UTC, e.g. "2026-07-17T10:03:00Z"
type Cursor = string; // opaque, provider-defined, durable across restarts
type Unsubscribe = () => void;

interface Page<T> {
  items: T[];
  nextCursor?: Cursor;
}
interface TimeRange {
  since: Iso8601;
  until?: Iso8601;
}

interface RepoRef {
  provider: string;
  owner: string;
  name: string;
  id?: string;
}
interface UserRef {
  login: string;
  displayName?: string;
  id?: string;
  kind: 'human' | 'bot';
}
```

## `forge.provider@1`

A normalized view of a code forge: commits, pull/merge requests, reviews, and
their live events.

### Capabilities

```ts
interface ForgeCapabilities {
  reviews: boolean; // can report reviews + reviewers
  reviewRequests: boolean; // can report review-requested state + ack write-back
  events: boolean; // supports live subscription (else poll-only)
  mergedBy: boolean; // can attribute the merge actor
  lineStats: boolean; // can report additions/deletions
}
```

### Data types

```ts
type PrState = 'open' | 'merged' | 'closed';
type ReviewDecision = 'pending' | 'approved' | 'changes_requested' | 'commented';

interface Commit {
  sha: string;
  author: UserRef;
  committedAt: Iso8601;
  mergedAt?: Iso8601; // landed on the default branch, if known
  prNumber?: number;
  additions?: number; // present iff capabilities.lineStats
  deletions?: number;
}

interface PullRequest {
  number: number;
  title: string;
  url: string;
  author: UserRef;
  state: PrState;
  createdAt: Iso8601;
  updatedAt: Iso8601;
  mergedAt?: Iso8601;
  mergedBy?: UserRef; // present iff capabilities.mergedBy
  closedAt?: Iso8601;
  reviewDecision: ReviewDecision;
  requestedReviewers: UserRef[];
  reviewRequestedAt?: Iso8601; // first review request — anchors the "waiting for review" series
  firstReviewAt?: Iso8601; // first human review — closes the waiting span
}

interface Review {
  prNumber: number;
  reviewer: UserRef;
  decision: ReviewDecision;
  submittedAt: Iso8601; // review latency = submittedAt − reviewRequestedAt
}
```

### Events

```ts
type ForgeEvent =
  | { kind: 'pr.opened'; pr: PullRequest }
  | { kind: 'pr.review_requested'; prNumber: number; reviewer: UserRef; at: Iso8601 }
  | { kind: 'pr.review_submitted'; review: Review }
  | { kind: 'pr.merged'; prNumber: number; mergedBy?: UserRef; at: Iso8601 }
  | { kind: 'pr.closed'; prNumber: number; at: Iso8601 }
  | { kind: 'commit.pushed'; commit: Commit };
```

### Interface

```ts
interface ForgeProvider {
  id(): string; // "github"
  capabilities(): ForgeCapabilities;
  supportsRepo(repo: RepoRef): boolean;

  listRepositories(cursor?: Cursor): Promise<Page<RepoRef>>;

  listCommits(repo: RepoRef, range: TimeRange, cursor?: Cursor): Promise<Page<Commit>>;
  listPullRequests(
    repo: RepoRef,
    opts: TimeRange & { states?: PrState[] },
    cursor?: Cursor,
  ): Promise<Page<PullRequest>>;
  listReviews(repo: RepoRef, range: TimeRange, cursor?: Cursor): Promise<Page<Review>>;

  // Live events — present iff capabilities.events
  subscribe?(repo: RepoRef, sink: (e: ForgeEvent) => void): Unsubscribe;

  // Ack write-back — present iff capabilities.reviewRequests; backs an inbox-item action
  markReviewRequestHandled?(repo: RepoRef, prNumber: number): Promise<void>;
}
```

## `ci.provider@1`

A normalized view of a CI system: current status, runs/jobs with timing, and the
custom per-file metrics a run may export.

### Capabilities

```ts
interface CiCapabilities {
  jobTiming: boolean; // per-job durations
  customMetrics: boolean; // .ah/metrics artifact ingestion
  events: boolean; // supports live subscription
  perProject: boolean; // reports a project/pipeline/workflow dimension
}
```

### Data types

```ts
type CiConclusion = 'success' | 'failure' | 'cancelled' | 'timed_out' | 'running' | 'queued';

interface CiStatus {
  // current head status
  repo: RepoRef;
  ref: string; // branch/tag/sha
  project?: string; // pipeline/workflow/project — present iff capabilities.perProject
  conclusion: CiConclusion;
  updatedAt: Iso8601;
}

interface CiRun {
  id: string;
  url: string;
  repo: RepoRef;
  ref: string;
  project?: string;
  commitSha?: string;
  conclusion: CiConclusion;
  startedAt: Iso8601;
  completedAt?: Iso8601;
  durationMs?: number;
}

interface CiJob {
  runId: string;
  name: string;
  project?: string;
  conclusion: CiConclusion;
  startedAt: Iso8601;
  completedAt?: Iso8601;
  durationMs?: number; // present iff capabilities.jobTiming
}

// One line of a .ah/metrics/*.jsonl artifact (see Plugin-Framework.md § CI Custom Metrics Scheme)
interface MetricRecord {
  metric: string;
  value: number;
  unit?: string;
  file?: string; // attributes the metric to a source path — enables per-file series
  labels?: Record<string, string>;
  ts?: Iso8601;
}
```

### Events

```ts
type CiEvent =
  | { kind: 'run.started'; run: CiRun }
  | { kind: 'run.completed'; run: CiRun } // carries the final conclusion
  | { kind: 'job.completed'; job: CiJob };
```

### Interface

```ts
interface CiProvider {
  id(): string; // "github-actions"
  capabilities(): CiCapabilities;
  supportsRepo(repo: RepoRef): boolean;

  currentStatus(repo: RepoRef, ref: string, project?: string): Promise<CiStatus[]>;
  listRuns(
    repo: RepoRef,
    range: TimeRange,
    opts?: { project?: string },
    cursor?: Cursor,
  ): Promise<Page<CiRun>>;
  listJobs(runId: string): Promise<CiJob[]>;

  // Custom metrics — present iff capabilities.customMetrics
  fetchMetrics?(run: CiRun): Promise<MetricRecord[]>;

  // Live events — present iff capabilities.events
  subscribe?(repo: RepoRef, sink: (e: CiEvent) => void): Unsubscribe;
}
```

## Sufficiency: repo-stats metrics ← contract

Every `repo-stats` panel metric derives from the contract above, which is the
test that the interfaces are complete:

| repo-stats metric                  | Derived from                                                                                                               |
| ---------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Merged commits                     | `listCommits` (count `mergedAt` in range)                                                                                  |
| Merged PRs                         | `listPullRequests({ states: ['merged'] })`                                                                                 |
| PRs-waiting-for-review time series | `PullRequest.reviewRequestedAt` → `firstReviewAt` spans, kept live by `pr.review_requested` / `pr.review_submitted` events |
| Human reviewer stats               | `listReviews` filtered to `reviewer.kind === 'human'`; latency = `submittedAt − reviewRequestedAt`                         |
| Current CI status                  | `currentStatus`                                                                                                            |
| CI-status time series              | `listRuns` conclusions bucketed over time                                                                                  |
| Average CI job time per project    | `listRuns` / `listJobs` `durationMs` grouped by `project`                                                                  |
| CI job-time time series            | `listRuns.durationMs` over time                                                                                            |
| Custom per-file metric series      | `fetchMetrics` → `timeseries/append` keyed by `(project, file, metric)`                                                    |

The `work-activity` (commercial) plugin reuses the _same_ `forge.provider` for
its `activity-feed` items (`review.performed` ← `pr.review_submitted`), which is
why these interfaces are candidates for host-level promotion.

## Conformance & fixtures

Following the [Plugin Framework testing
strategy](Plugin-Framework.md#testing-strategy):

- **T0** — the types here have a shared schema; provider outputs and consumer
  inputs both validate against it.
- **T1 (provider golden)** — recorded forge/CI **API responses** (fixtures, no
  live network) → the provider's normalized `PullRequest` / `Commit` / `CiRun` /
  `MetricRecord` golden. This pins each provider's normalization independently of
  the live service.
- **T1 (consumer golden)** — `repo-stats` given a golden normalized model → its
  golden `AnalyticsRollup` / `panel` frame / `inbox/upsert` items. The golden
  normalized model is the seam that decouples provider tests from aggregator
  tests, so a new forge is validated by one fixture set, not a full re-test of
  the aggregator.

Recorded API-response fixtures follow the framework's data-management rules:
prefer a small generator where the shape is regular; keep normalized-model
goldens (text, diffable) in-repo; annex only large raw captures.

### Reference implementations (X9c)

Real, live-API-capable provider plugins implementing these frozen contracts live
under `js-libs/plugin-host/tests/fixtures/plugins-live-x9c/`:

- `github` / `gitlab` — real `forge.provider@1` plugins that make genuine GitHub
  REST and GitLab REST (v4) calls (authenticated with the
  provider-owned `github_token` / `gitlab_token` secret), following Link-header /
  `X-Next-Page` pagination and respecting `X-RateLimit-*` / `Retry-After` /
  `429` backoff, then normalizing actual API response JSON into the model above.
- `github-actions` — a real `ci.provider@1` plugin: runs/jobs with durations,
  current status per workflow, and `fetchMetrics` that downloads and unzips a run
  artifact to ingest `.ah/metrics/*.jsonl` into `MetricRecord` per-file series.

Each provider uses an **injectable HTTP transport seam** (`http.mjs`): production
uses real `fetch`; tests replay recorded API responses (matched by method + URL,
sequencing paginated follows and rate-limit retries) so conformance is verified
deterministically with no live network. The `github` and `gitlab` providers
normalize to the identical frozen shape, and the platform-agnostic `repo-stats`
aggregator composes over all three **unchanged** — the concrete proof that adding
a forge/CI system is a new provider package and no aggregator change.

## Open questions

Decisions locked during design review:

1. **Waiting-for-review computation** — _Resolved:_ the provider supplies
   timestamps + events and the **consumer** (`repo-stats`) computes the waiting
   series, keeping providers thin and uniform.
2. **Backfill vs incremental** — _Resolved:_ one `listX(range, cursor)` path; the
   first poll uses a configured backfill window, subsequent polls resume from the
   cursor.
3. **`project` identity** — _Resolved:_ a free-form provider string in v1; revisit
   only if cross-provider correlation needs a structured id.
4. **Issue tracking** — _Resolved:_ a separate future `tracker.provider@1`
   interface, out of scope here, so `forge.provider` stays about code/review/CI;
   `work-activity`'s `issue.created` will use it.
5. **Promotion** — _Resolved:_ keep `forge.provider` / `ci.provider` owned by
   `repo-stats` initially; promote to host-level shared contracts at the Plugin
   Framework X6 stabilization milestone.
