---
title: Scheduled Tasks
status: Draft
last_updated: 2026-06-09
---

# Scheduled Tasks

<!-- cspell:words rrule iana hourly RRULE cronstrue presets daycount catchup nextfire misfire startup-only hashtag hashtags devops timezones startingdeadline misfires Quartz idempotency dynaconf rrules calendaring iCalendar -->

## Summary

A **Scheduled Task** is a regular Agent Harbor task whose execution is
triggered automatically on a schedule rather than (only) by a direct
operator invocation. The task definition reuses every parameter of
`ah task create` (prompt, executor, agent / model, sandbox profile,
workspace, fleet, delivery settings, etc.) and adds **scheduling
options** (cron expression, interval, timezone, jitter, concurrency
policy, misfire policy, history retention).

Scheduled Tasks subsume the "delegated agent that wakes up
periodically" use case from
[Delegated-Agent-Layer](Delegated-Agent-Layer.md):

- A **marketing agent** that scans configured hashtags every hour and
  replies per the marketing `AGENTS.md`.
- A **security agent** that runs a curated check daily at 03:00 UTC
  and posts results to a chat channel.
- A **research agent** that summarizes news feeds every morning at
  09:00 in the operator's local timezone.
- A **periodic cleanup** that vacuums stale workspaces every Sunday.

Where a Delegated Agent is **event-driven** (an inbound message
arrives, the host spawns a session per `scope_key`), a Scheduled
Task is **time-driven**: the scheduler fires at a configured cadence
and the host launches a normal task. The launched task can itself be
a delegated-agent session — but it can equally be a regular task on
the operator's primary workspace, with no AMPA adapters involved.

## Goals

- **Reuse the task pipeline.** A scheduled run goes through the same
  `POST /api/v1/tasks` path as an operator-launched task; the executor
  placement, sandbox provisioning, snapshot creation, delivery
  handling, and observability surfaces work unchanged.
- **Operator-friendly schedule authoring.** Most operators will
  describe schedules conversationally ("every weekday at 9am Berlin
  time"). The schedule spec therefore accepts a natural-language hint
  field that the Manager Agent stores verbatim; the cron / interval
  fields are authored from the hint by the manager agent or directly
  by power users.
- **Cron-syntax-compatible.** Anyone who has used `crontab`, GitHub
  Actions, or Kubernetes CronJobs can paste their existing schedule
  expression and have it work. The same parser also accepts ISO 8601
  durations (`PT2H`, `PT30M`) for interval triggers and an
  RRULE-shape subset for richer recurrence.
- **Timezone-aware.** Schedules default to UTC; an IANA timezone
  string (`Europe/Berlin`) shifts the wall-clock interpretation.
  Daylight-savings transitions are explicit (skip / repeat / take
  earliest match).
- **Concurrency-safe.** Operators choose `Allow`, `Forbid`, or
  `Replace` semantics when a previous run is still in flight.
- **Jitter to avoid thundering herd.** A configurable random offset
  spreads the actual fire time across a window.
- **Catch-up policy.** When the scheduler comes back online after a
  host downtime, the operator decides whether missed runs catch up
  (bounded by a window) or are simply skipped.
- **Observability.** Every scheduled run produces a row in
  `scheduled_task_runs` linking back to the actual task / session ID
  in the regular task store, so the WebUI / TUI / CLI tooling that
  exists for tasks just works.

## Non-Goals

- **Real-time / sub-minute triggers.** Scheduled Tasks are coarse:
  the minimum guaranteed precision is one minute (matching cron and
  GitHub Actions). Sub-minute periodic triggers are explicitly out of
  scope — operators that need them should run a long-lived task with
  an internal loop.
- **Fan-out across resources.** A single Scheduled Task fires once
  per cadence. Operators that need parallel coverage across multiple
  repositories / workspaces / agents create multiple Scheduled Tasks
  (or use a single task with parallel branches inside).
- **Event triggers.** Webhook / push-driven triggers are a different
  feature; the Scheduled Tasks subsystem is strictly time-driven.
  Cross-cutting infrastructure (e.g. AMPA inbound, GitHub PR events)
  is handled by the Delegated Agent layer or by task-creation REST
  endpoints called from external systems.
- **Workflow orchestration.** No DAG of dependent runs; no
  "task B fires after task A succeeds" semantics. Each Scheduled
  Task is independent. Operators that need DAGs use the
  Task-Orchestration-SDK from inside a manager-agent task.
- **Replacement of `ah task create` semantics.** Scheduling adds a
  trigger; it never changes how an individual task runs. A scheduled
  run and an operator-launched run with the same parameters are
  indistinguishable downstream.

## Relationship to existing systems

| Existing system                                                                 | How Scheduled Tasks use it                                                                                                                                                                                                                                                     |
| ------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [CLI § ah task create](CLI.md#ah-task-create)                                   | A `task` target's payload carries the same field shape that `ah task create` accepts on the command line. The scheduler posts it to the equivalent REST endpoint on fire.                                                                                                      |
| [REST § POST /api/v1/tasks](REST-Service/API.md)                                | Every scheduled run posts to the regular task-creation endpoint. The returned `task_id` is recorded on the run row.                                                                                                                                                            |
| [Delegated-Agent-Layer](Delegated-Agent-Layer.md)                               | A scheduled task's `delegated_agent_inbound` target names an `agent_id` to make its run go through a delegated-agent session (workspace template, tool allowlist, draft approval). The Delegated Agent owns content + scope; the Scheduled Task owns the cadence + the prompt. |
| [Manager-Agent](Manager-Agent.md)                                               | Owns scheduled tasks (CRUD via REST + manager-tool surface). Authors schedule specs conversationally.                                                                                                                                                                          |
| [Notification-Routing](Notification-Routing.md)                                 | Schedule-misfire alerts, "scheduled task is stuck" notifications, and run-failure reports publish through Notification Routing.                                                                                                                                                |
| [Sandbox-Profiles](Sandbox-Profiles.md), [Workspaces](Workspaces.md)            | The launched task uses the regular sandbox + workspace primitives. The Scheduled Task only stores references / overrides.                                                                                                                                                      |
| [Executor-Enrollment § 6.8](Executor-Enrollment.md#68-capability-advertisement) | When a run fires, executor placement uses the same matcher. If no executor matches the task's `required_executor_features`, the run is recorded as failed with the structured `NoMatchingExecutor` reason.                                                                     |
| [Configuration](Configuration.md)                                               | Schedule-related defaults (default timezone, default jitter cap, default history retention) live in the standard layered config.                                                                                                                                               |
| [Long-Horizon-Task-Execution](Long-Horizon-Task-Execution.md)                   | A scheduled run that itself spawns a long-horizon manager-agent task uses Long-Horizon machinery downstream unchanged.                                                                                                                                                         |

## Architecture

```
┌─────────────────────────────────────────────────────────────────────┐
│  Operator / Manager Agent                                            │
│                                                                       │
│  Describes schedule in natural language.                              │
│  Calls manager.scheduled_task.create / pause / trigger / show_runs.   │
│  Or uses ah task --schedule on the CLI.                               │
└────────────────────────────┬────────────────────────────────────────┘
                             │
                             │   REST: /api/v1/scheduled-tasks
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Scheduled Task Configuration (DB)                                   │
│                                                                       │
│   schedule:  cron | interval | rrule + timezone + jitter             │
│   target: task payload | delegated-agent inbound                     │
│   concurrency_policy: Allow | Forbid | Replace                       │
│   misfire_policy: RunOnce | RunAll (catch_up_window_secs)            │
│   history retention: max_completed_runs, max_failed_runs             │
│   paused: bool                                                       │
└────────────────────────────┬────────────────────────────────────────┘
                             │
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Scheduler Runtime  (background tokio task per AH host)              │
│                                                                       │
│   - Loads enabled scheduled-task rows.                                │
│   - Computes next_fire_at per schedule + timezone + jitter.           │
│   - Sleeps until next_fire_at.                                        │
│   - On fire:                                                          │
│      a. Apply concurrency_policy against in-flight runs.              │
│      b. Insert scheduled_task_runs row (state = Provisioning).        │
│      c. POST /api/v1/tasks with the task payload → returns task_id.   │
│      d. Update run row with task_id (state = Running).                │
│      e. Recompute next_fire_at; sleep.                                │
│   - On host startup:                                                  │
│      a. Per row, evaluate misfire_policy against missed window.       │
│      b. RunOnce: fire immediately once if any missed, then resume.   │
│      c. RunAll: enqueue up to ceil(missed / interval) catch-up fires. │
└────────────────────────────┬────────────────────────────────────────┘
                             │
       ┌─────────────────────┼─────────────────────┐
       ▼                     ▼                     ▼
   Regular task         scheduled_task_runs    Notification Routing
   pipeline             (audit + history)      (failure / stuck alerts)
   (executor,
    sandbox,
    delivery)
```

## Scheduling model

### Schedule spec format

A `ScheduleSpec` carries one of three variants plus shared
timezone / jitter / concurrency fields:

```rust
pub struct ScheduleSpec {
    /// One of: Cron, Interval, RRule, or NaturalLanguageOnly (manager-agent placeholder).
    pub trigger: ScheduleTrigger,
    /// IANA timezone name; defaults to "UTC".
    pub timezone: String,
    /// Optional random offset, capped (e.g. 0..=600 seconds).
    pub jitter_secs: u32,
    /// Optional natural-language description authored by the operator or manager agent.
    /// Stored verbatim for display + manager-agent round-tripping.
    pub natural_language_hint: Option<String>,
}

pub enum ScheduleTrigger {
    /// 5-field POSIX cron, with the 6th-field (seconds) extension OFF
    /// (matching GitHub Actions / Kubernetes CronJobs). Optional 7th field
    /// (year) tolerated for Quartz compatibility.
    Cron { expression: String },

    /// ISO 8601 duration (e.g. "PT2H", "PT30M", "P1D").
    Interval { iso8601_duration: String, anchor: Option<DateTime<Utc>> },

    /// RFC 5545 RRULE subset (FREQ + INTERVAL + BYDAY + BYHOUR + BYMINUTE + UNTIL + COUNT).
    RRule { rrule: String },
}
```

Worked examples:

```yaml
# Every hour, at minute 0 (cron)
trigger:
  Cron:
    expression: '0 * * * *'
timezone: 'UTC'
jitter_secs: 30

# Every weekday at 9:15 AM Berlin time
trigger:
  Cron:
    expression: '15 9 * * 1-5'
timezone: 'Europe/Berlin'
jitter_secs: 0
natural_language_hint: 'every weekday at 9:15am Berlin time'

# Every two hours, anchored to a specific epoch start
trigger:
  Interval:
    iso8601_duration: 'PT2H'
    anchor: '2026-01-01T00:00:00Z'
timezone: 'UTC'
jitter_secs: 120

# RFC 5545 RRULE: first Monday of every month at 09:00 Europe/London
trigger:
  RRule:
    rrule: 'FREQ=MONTHLY;BYDAY=1MO;BYHOUR=9;BYMINUTE=0'
timezone: 'Europe/London'
```

#### Cron syntax accepted

- Five fields: minute, hour, day-of-month, month, day-of-week.
- Day-of-week names (`MON`..`SUN`), month names (`JAN`..`DEC`).
- Ranges, step values (`*/15`), and lists (`1,15,30`).
- The day-of-month / day-of-week pair follows POSIX "OR" semantics
  (a match in either field qualifies), matching common cron
  implementations. Operators who need AND semantics use RRULE.
- Predefined aliases: `@yearly`, `@monthly`, `@weekly`, `@daily`,
  `@hourly` are accepted (mapping to canonical expressions). The
  alias `@reboot` is **explicitly rejected** because it has no
  defined meaning in the AH scheduler (the scheduler runs whenever
  the host is up).
- The 6th seconds field (Quartz / `cron` rust crate) is **rejected**
  — Scheduled Tasks operate at one-minute precision per the
  non-goals.

#### Interval syntax

- ISO 8601 duration. Implementation parses `PT*H*M*S` plus
  day-level forms (`P1D`, `P7D`).
- Without `anchor`, the first fire occurs `iso8601_duration` after the
  scheduled-task row's `created_at` (rounded up to the next minute).
- With `anchor`, fires occur at `anchor + N * iso8601_duration` for
  the smallest `N` placing the time at-or-after `now()`.

#### RRULE syntax (subset)

The accepted RRULE subset matches what Temporal / Prefect / Apache
Airflow expose as portable recurrence rules:

- `FREQ` ∈ {`MINUTELY`, `HOURLY`, `DAILY`, `WEEKLY`, `MONTHLY`,
  `YEARLY`}.
- `INTERVAL` (integer, default 1).
- `BYDAY` (e.g. `MO,TU,WE,TH,FR` or `1MO` for "first Monday").
- `BYHOUR`, `BYMINUTE`, `BYMONTH`, `BYMONTHDAY`.
- `UNTIL` (inclusive end) or `COUNT` (number of fires; once reached
  the scheduled task auto-pauses).
- `BYSECOND` is **rejected**.

### Timezone semantics

- `timezone` is an IANA name. The host loads it via the standard
  `chrono-tz` table.
- For `Cron` and `RRule` triggers, the wall-clock fields are
  interpreted in the configured timezone. The runtime converts the
  candidate fire to UTC for sleeping.
- For `Interval`, the duration is timezone-agnostic; `anchor` is
  always UTC.
- **DST handling:**
  - Spring-forward (the wall clock skips an hour): a schedule that
    falls in the gap fires once, at the first valid wall-clock time
    after the gap.
  - Fall-back (the wall clock repeats an hour): a schedule that
    matches both passes fires **once**, at the first match.
  - The DST policy is fixed by spec; operators that need different
    semantics are pointed at RRULE with explicit `BYHOUR`.

### Jitter

A non-zero `jitter_secs` adds a uniform-random offset in
`[0, jitter_secs]` to each computed fire time. The seed is the
scheduled-task ID + fire epoch, so the jittered fire is deterministic
per (task, base-time) pair (useful for tests and for spreading load
predictably across a fleet of AH hosts).

Bound: implementations cap `jitter_secs` at a host-config limit
(default 3600). Larger values are rejected at the REST layer.

### Concurrency policy

```rust
pub enum ConcurrencyPolicy {
    /// Allow a new run to start even if the previous run is still in flight.
    /// Default. Equivalent to Kubernetes CronJobs concurrencyPolicy: Allow.
    Allow,
    /// Skip the new fire if a previous run is still in flight. The skipped
    /// fire is recorded as a "Skipped(reason=ConcurrencyForbid)" run row.
    /// Equivalent to Kubernetes CronJobs concurrencyPolicy: Forbid.
    Forbid,
    /// Cancel the in-flight previous run and start the new one. Equivalent to
    /// Kubernetes CronJobs concurrencyPolicy: Replace.
    Replace,
}
```

"In flight" means `state ∈ {Provisioning, Running}`. A `Replace`
cancellation goes through the normal task-cancel endpoint and is
recorded.

### Misfire policy

When the scheduler comes back online after a host downtime, missed
fires need a policy:

```rust
pub enum MisfirePolicy {
    /// If any fires were missed, run once immediately; subsequent missed fires
    /// are skipped. Sufficient for most "every hour" cases. Default.
    RunOnce,
    /// Catch up missed fires up to `catch_up_window_secs` back.
    /// Each catch-up fire is recorded as a separate run.
    RunAll { catch_up_window_secs: u32 },
}
```

`catch_up_window_secs` defaults to 21600 (six hours) when
`RunAll` is selected without an explicit value.

`startingDeadlineSeconds` (Kubernetes CronJobs) is approximated by
`RunOnce` + a host configuration "if a fire is more than N seconds
late, treat it as missed and apply the misfire policy". This avoids
firing a scheduled run "for last Tuesday" because the host happened
to come back up.

### History retention

```rust
pub struct HistoryRetention {
    /// Default: 100. Older completed rows are pruned at the next reap pass.
    pub max_completed_runs: u32,
    /// Default: 100. Older failed rows are pruned at the next reap pass.
    pub max_failed_runs: u32,
}
```

Pruning runs daily. Run rows older than retention are deleted; the
underlying task records (which the regular task-pipeline owns) are
governed by the regular task-record retention policy and are
**not** deleted by the scheduled-task reaper.

## Task spec (the target union)

What a fire does is the scheduled task's `target`, the Rust type
`ScheduledTaskSpec` (`crates/ah-domain-types/src/scheduled_task.rs`). It is a
tagged union, serialized with a snake_case `kind` tag, so a target names one
kind of work rather than carrying the union of every field:

```rust
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduledTaskSpec {
    /// `"kind": "task"`. The fire posts `task_payload_json` to
    /// `POST /api/v1/tasks`. The payload is that endpoint's request body —
    /// the same fields `ah task create` accepts (prompt, workspace, repository,
    /// agents, sandbox, working-copy mode, delivery, labels, …) — and the
    /// scheduler stores it as opaque JSON; the task endpoint validates it.
    Task {
        task_payload_json: serde_json::Value,
    },

    /// `"kind": "delegated_agent_inbound"`. The fire delivers a synthetic
    /// inbound message to a delegated agent on the configured `scope_key`,
    /// which runs it through the delegated-agent session machinery
    /// (workspace template, tool allowlist, draft approval).
    DelegatedAgentInbound {
        agent_id: DelegatedAgentId,
        scope_key: String,
        inbound_payload_json: serde_json::Value,
    },
}
```

A `task` fire records the created task on the run row (`target_task_id`); a
`delegated_agent_inbound` fire records the session it reached
(`target_session_id`). The one-off `override_prompt` of
[`trigger`](#lifecycle-controls) replaces `task_payload_json.prompt`.

☐ **Planned: `workflow`.** [Extension-owned schedules](#planned-changes-extension-owned-schedules)
add a third variant, which does not exist in the code yet:

```rust
    /// `"kind": "workflow"` (planned). The fire creates one workflow task that
    /// runs `workflow_ref` on the Generalized Workflow Engine in a
    /// server-managed working copy of `repository` in `workspace_id`, with
    /// `input_json` (owner key, scope and resolved options) as its input.
    Workflow {
        workflow_ref: String,          // ah-lib reference, resolved at materialization
        workspace_id: WorkspaceId,
        repository: Option<String>,    // canonical repository; None for workspace scope
        input_json: serde_json::Value,
    },
```

## REST API surface

All endpoints are tenant-scoped. Authorization: the creator
(`created_by_ah_user_id`) plus users with the `scheduled_task.admin`
role can CRUD; `scheduled_task.read` allows list / get / show_runs.

### Scheduled tasks (CRUD)

```
POST   /api/v1/scheduled-tasks                       body: NewScheduledTask
GET    /api/v1/scheduled-tasks                       ?workspace_id=&paused=&include_disabled=
GET    /api/v1/scheduled-tasks/{id}
PATCH  /api/v1/scheduled-tasks/{id}
DELETE /api/v1/scheduled-tasks/{id}                  soft delete (status=Disabled)
```

`NewScheduledTask` body:

```json
{
  "name": "marketing-hashtag-hourly",
  "description": "Reply to dev hashtags every hour per marketing AGENTS.md",
  "schedule": {
    "trigger": { "Cron": { "expression": "0 * * * *" } },
    "timezone": "UTC",
    "jitter_secs": 60,
    "natural_language_hint": "every hour"
  },
  "target": {
    "kind": "delegated_agent_inbound",
    "agent_id": "<da-marketing-id>",
    "scope_key": "hashtag:#dev",
    "inbound_payload_json": {
      "text": "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md."
    }
  },
  "concurrency_policy": "Forbid",
  "misfire_policy": { "RunOnce": {} },
  "history_retention": { "max_completed_runs": 200, "max_failed_runs": 50 }
}
```

`PATCH` accepts a partial body; fields not present are unchanged.

### Lifecycle controls

```
POST   /api/v1/scheduled-tasks/{id}/pause                body: {}
POST   /api/v1/scheduled-tasks/{id}/resume               body: {}
POST   /api/v1/scheduled-tasks/{id}/trigger              body: { "override_prompt"?, "labels"? }
```

- `pause` — sets `paused = true`; no further fires until resumed.
  In-flight runs continue.
- `resume` — clears `paused`; the scheduler recomputes `next_fire_at`
  from the current wall clock (no catch-up of fires that would have
  happened while paused — that semantics is the misfire policy, which
  applies to _host_ downtime only).
- `trigger` — fires immediately, regardless of schedule. Subject to
  the same `concurrency_policy`. An optional `override_prompt` lets
  the operator run the schedule once with a one-off prompt without
  editing the stored `target`.

### Run history

```
GET    /api/v1/scheduled-tasks/{id}/runs                 ?since=&state=&limit=
GET    /api/v1/scheduled-tasks/{id}/runs/{run_id}
POST   /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel body: {}
```

`GET runs` returns the most recent runs (subject to
`history_retention`). Each row carries:

```json
{
  "id": "stk-run-01H8E...",
  "scheduled_task_id": "stk-01H7...",
  "fire_at": "2026-06-09T09:00:00Z",
  "started_at": "2026-06-09T09:00:14Z",
  "finished_at": "2026-06-09T09:03:48Z",
  "state": "Succeeded",
  "task_id": "task-01H8E...",
  "skipped_reason": null,
  "failure_reason": null
}
```

`POST /runs/{run_id}/cancel` cancels the underlying task (if still in
flight); the run row updates to `Cancelled`.

The `state` enum:

```rust
pub enum RunState {
    Pending,        // queued by scheduler, task not yet POSTed
    Provisioning,   // task POSTed, awaiting executor placement
    Running,        // task is executing
    Succeeded,
    Failed,
    Cancelled,
    Skipped,        // concurrency_policy = Forbid kept it from starting
    Replaced,       // concurrency_policy = Replace cancelled this one
}
```

### Convenience endpoints

```
GET    /api/v1/scheduled-tasks/{id}/next-fires           ?count=5     compute upcoming fires (dry-run)
POST   /api/v1/scheduled-tasks/validate-schedule         body: { schedule: ScheduleSpec }
                                                                       parses + computes the next 5 fires;
                                                                       useful for the WebUI / TUI Options dialog
```

`validate-schedule` is the dry-run hook that the WebUI / TUI use when
the operator types a cron expression — the server returns the parsed
schedule + a preview of the next five wall-clock fires in the
configured timezone, so the operator sees "did I write this right?"
without saving.

## Database schema

```sql
CREATE TABLE scheduled_tasks (
    id                       TEXT PRIMARY KEY,                    -- UUIDv7
    tenant_id                TEXT NOT NULL,
    workspace_id             TEXT,                                -- optional; constrains tenant-scoped listing
    name                     TEXT NOT NULL,
    description              TEXT,
    created_by_ah_user_id    TEXT NOT NULL,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL,

    -- Schedule (stored as JSON blob; the Rust type ScheduleSpec).
    schedule_jsonb           BLOB NOT NULL,

    -- Target (stored as JSON blob; the Rust type ScheduledTaskSpec).
    target_spec_jsonb        BLOB NOT NULL,

    concurrency_policy       TEXT NOT NULL,                       -- Allow | Forbid | Replace
    misfire_policy_jsonb     BLOB NOT NULL,                       -- RunOnce | RunAll { catch_up_window_secs }
    history_retention_jsonb  BLOB NOT NULL,                       -- HistoryRetention

    -- Lifecycle.
    paused                   INTEGER NOT NULL DEFAULT 0,           -- 0 = enabled, 1 = paused
    status                   TEXT NOT NULL,                       -- Enabled | Disabled (soft-delete)

    -- Scheduler bookkeeping.
    last_fire_at             TEXT,                                -- last time a run was started
    next_fire_at             TEXT,                                -- cached next fire (UTC), recomputed on each fire / patch
    last_known_host_id       TEXT                                 -- host that last computed next_fire_at (for multi-host coordination)
);
CREATE INDEX scheduled_tasks_tenant ON scheduled_tasks (tenant_id, status);
CREATE INDEX scheduled_tasks_workspace ON scheduled_tasks (workspace_id);
CREATE INDEX scheduled_tasks_next_fire ON scheduled_tasks (paused, next_fire_at) WHERE status = 'Enabled';

CREATE TABLE scheduled_task_runs (
    id                       TEXT PRIMARY KEY,                    -- UUIDv7
    scheduled_task_id        TEXT NOT NULL REFERENCES scheduled_tasks(id),
    fire_at                  TEXT NOT NULL,                       -- the scheduled wall-clock time (in UTC)
    enqueued_at              TEXT NOT NULL,                       -- when the scheduler created this row
    started_at               TEXT,                                -- when POST /api/v1/tasks returned
    finished_at              TEXT,                                -- terminal transition
    state                    TEXT NOT NULL,                       -- Pending | Provisioning | Running | Succeeded | Failed | Cancelled | Skipped | Replaced
    task_id                  TEXT,                                -- regular task id, NULL if Skipped / Pending
    skipped_reason           TEXT,                                -- "ConcurrencyForbid" | "Misfire"
    failure_reason           TEXT,                                -- structured error if Failed
    extras_jsonb             BLOB                                 -- e.g. catch-up batch id, override prompt id
);
CREATE INDEX scheduled_task_runs_scheduled_task ON scheduled_task_runs (scheduled_task_id, fire_at);
CREATE INDEX scheduled_task_runs_state ON scheduled_task_runs (state);
CREATE INDEX scheduled_task_runs_terminal ON scheduled_task_runs (scheduled_task_id, finished_at) WHERE finished_at IS NOT NULL;
```

Same JSON-blob convention as the delegated-agent schema (per the
F.1 milestone learnings): postcard cannot round-trip serde
adjacently-tagged enums without an envelope; JSON tolerates every
shape and stays dev-tool inspectable.

## Manager-Agent tool surface

The Manager Agent gets thin wrappers around the REST endpoints,
namespaced `manager.scheduled_task.*`:

| Tool                                   | Purpose                                                                  |
| -------------------------------------- | ------------------------------------------------------------------------ |
| `manager.scheduled_task.create`        | Create from a structured body or from a natural-language description.    |
| `manager.scheduled_task.list`          | List the tenant's scheduled tasks (optionally filtered by workspace).    |
| `manager.scheduled_task.show`          | Read one (config + next 5 fires + last 10 runs in one shot).             |
| `manager.scheduled_task.update`        | Patch a subset of fields.                                                |
| `manager.scheduled_task.pause`         | Pause.                                                                   |
| `manager.scheduled_task.resume`        | Resume.                                                                  |
| `manager.scheduled_task.trigger`       | Fire immediately (optionally with a one-off override prompt).            |
| `manager.scheduled_task.delete`        | Disable (soft-delete).                                                   |
| `manager.scheduled_task.show_runs`     | Recent runs for a scheduled task.                                        |
| `manager.scheduled_task.cancel_run`    | Cancel an in-flight run.                                                 |
| `manager.scheduled_task.parse_natural` | Translate "every Monday at 9am Berlin" into a `ScheduleSpec` for review. |

`parse_natural` is implemented host-side (no LLM round-trip) using a
small grammar; it returns the proposed `ScheduleSpec` plus a
human-readable echo (`"Cron 0 9 * * 1, Europe/Berlin"`) and the next
five wall-clock fires.

## Scheduler runtime

The scheduler is a singleton background tokio task per AH host:

```rust
pub async fn run(store: Arc<ScheduledTaskStore>, clock: Arc<dyn Clock>, ...) -> Result<()> {
    loop {
        let now = clock.now();
        let due = store.due_now(now).await?;
        for row in due {
            // concurrency policy
            match row.concurrency_policy {
                Allow => spawn_fire(row, /* allow_concurrent */ true).await?,
                Forbid => {
                    if has_in_flight_run(&row).await? {
                        record_skip(&row, "ConcurrencyForbid").await?;
                        continue;
                    }
                    spawn_fire(row, /* allow_concurrent */ false).await?;
                }
                Replace => {
                    cancel_in_flight_runs(&row).await?;
                    spawn_fire(row, /* allow_concurrent */ false).await?;
                }
            }
            store.advance_next_fire(&row, now).await?;
        }
        let sleep_until = store.earliest_next_fire().await?;
        sleep_until_or_signal(sleep_until).await;
    }
}
```

`due_now` returns rows where `next_fire_at <= now && !paused && status = Enabled`.

`advance_next_fire` recomputes the next fire from the schedule
spec + the current `now` (so two fires that should have happened in
the same tick are not coalesced unless the misfire policy says so).

**Multi-host coordination.** When multiple AH hosts run against the
same database, a row's "fire ownership" for a given `fire_at` is
claimed by the first host to insert the matching `scheduled_task_runs`
row (the `(scheduled_task_id, fire_at)` pair has a unique index on the
runs table). Late-claiming hosts observe the row and skip. This is
the same idempotency pattern Notification Routing uses for delivery
deduplication. Refer to
[Notification-Routing § "Delivery deduplication"](Notification-Routing.md)
for the analogous mechanism.

**Reaper.** A separate daily reaper applies `history_retention` by
deleting old `scheduled_task_runs` rows. Run rows that link to
in-flight task rows are not deleted regardless of age.

## CLI surface

`ah task --schedule <SPEC>` upgrades the regular `ah task create`
flow into a scheduled-task creation. See
[CLI § Scheduled Tasks](CLI.md#scheduled-tasks) for the full surface.

In summary:

```text
ah task --schedule "0 * * * *" --timezone "UTC" --prompt "..."
ah task --schedule "@daily" --timezone "Europe/Berlin" --prompt "..."
ah task --schedule "every 2 hours" --jitter 60 --prompt "..."
ah task --schedule "FREQ=WEEKLY;BYDAY=MO" --prompt "..."
ah scheduled-task list
ah scheduled-task show <ID>
ah scheduled-task pause <ID>
ah scheduled-task resume <ID>
ah scheduled-task trigger <ID> [--override-prompt "..."]
ah scheduled-task delete <ID>
ah scheduled-task runs <ID> [--state running|...] [--since <TS>] [--limit <N>]
```

## Worked examples

### Marketing agent monitoring hashtags every hour

```json
{
  "name": "marketing-hashtag-hourly",
  "description": "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md.",
  "schedule": {
    "trigger": { "Cron": { "expression": "0 * * * *" } },
    "timezone": "UTC",
    "jitter_secs": 60,
    "natural_language_hint": "every hour"
  },
  "target": {
    "kind": "delegated_agent_inbound",
    "agent_id": "<acme-mastodon-growth-id>",
    "scope_key": "hashtag:#dev",
    "inbound_payload_json": {
      "text": "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md."
    }
  },
  "concurrency_policy": "Forbid",
  "misfire_policy": { "RunOnce": {} },
  "history_retention": { "max_completed_runs": 200, "max_failed_runs": 50 }
}
```

The Manager Agent authors this from chat:

> "Set up a marketing hourly hashtag scan."

The manager calls
`manager.scheduled_task.parse_natural("every hour")` → server returns
`Cron 0 * * * *`. The manager calls
`manager.scheduled_task.create` with the body above. Subsequent
runs each fire a fresh delegated-agent session per the existing
F-phase machinery.

### Daily summary at 9am Berlin

```json
{
  "name": "daily-news-summary-berlin",
  "schedule": {
    "trigger": { "Cron": { "expression": "0 9 * * *" } },
    "timezone": "Europe/Berlin",
    "jitter_secs": 0,
    "natural_language_hint": "every weekday at 9am Berlin time"
  },
  "target": {
    "kind": "task",
    "task_payload_json": {
      "prompt": "Summarize yesterday's product news from the configured RSS feeds and post a Markdown digest to the operator's chat channel.",
      "workspace_id": "<ops-workspace-id>",
      "agents": [{ "kind": "claude", "model": "sonnet" }],
      "sandbox_profile_id": "<ops-readonly-sandbox-id>",
      "delivery": "patch",
      "labels": { "channel": "research" }
    }
  },
  "concurrency_policy": "Allow",
  "misfire_policy": { "RunAll": { "catch_up_window_secs": 21600 } }
}
```

If the AH host is offline overnight and comes back at 09:35 Berlin,
`RunAll(21600)` triggers one catch-up fire for the 09:00 fire (still
within the six-hour window), then resumes normal cadence for the
next day's 09:00 fire.

### Periodic web-site visit

```json
{
  "name": "competitor-headlines-2h",
  "schedule": {
    "trigger": { "Interval": { "iso8601_duration": "PT2H", "anchor": null } },
    "timezone": "UTC",
    "jitter_secs": 300,
    "natural_language_hint": "every 2 hours"
  },
  "target": {
    "kind": "task",
    "task_payload_json": {
      "prompt": "Visit the configured competitor URLs; surface relevant headlines for the operator's review queue.",
      "workspace_id": "<research-workspace-id>",
      "agents": [{ "kind": "claude", "model": "sonnet" }],
      "sandbox_profile_id": "<research-browser-sandbox-id>",
      "labels": { "channel": "research" }
    }
  },
  "concurrency_policy": "Replace",
  "misfire_policy": { "RunOnce": {} }
}
```

`Replace` is appropriate because a stuck previous run would mean the
"fresh headlines" check missed its slot; cancelling the stuck task
and starting fresh is better than queueing up.

## Research notes: modern cron alternatives

The schedule format draws from the operator-facing surfaces of these
systems:

| System                                                                                                                           | Influence on the Scheduled Tasks spec                                                                                                                                                                                         |
| -------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **systemd timers** (`OnCalendar=`, `AccuracySec=`, `RandomizedDelaySec=`, `Persistent=`)                                         | Inspired `jitter_secs` (≈ `RandomizedDelaySec`) and the `MisfirePolicy::RunOnce` semantics (≈ `Persistent=true`).                                                                                                             |
| **GitHub Actions** (`on.schedule.cron`)                                                                                          | 5-field POSIX cron without the seconds field; no `@reboot`; UTC default; one-minute precision. Scheduled Tasks adopt the same surface so paste-from-Actions works.                                                            |
| **Quartz Scheduler / Jenkins** (calendar-based + tag-based)                                                                      | Inspired the optional 7th-field tolerance in cron parsing (silently dropped, with a warning) so Quartz expressions paste without surprise.                                                                                    |
| **Temporal Schedule API** (`Cron` + `Interval` + signal triggers, `OverlapPolicy`, `CatchupWindow`)                              | Direct ancestor of `ConcurrencyPolicy` (Temporal's `OverlapPolicy::Skip/BufferOne/CancelOther/AllowAll` mapped down to `Forbid/Replace/Allow`) and `MisfirePolicy::RunAll.catch_up_window_secs` (≈ Temporal's CatchupWindow). |
| **Apache Airflow** (DAG schedule, presets, timezone)                                                                             | Adopted the alias convention (`@daily`, `@hourly`, etc.) and the IANA timezone semantics. Catchup-on-startup is Airflow's `catchup` DAG arg.                                                                                  |
| **Kubernetes CronJobs** (`concurrencyPolicy`, `startingDeadlineSeconds`, `successfulJobsHistoryLimit`, `failedJobsHistoryLimit`) | Direct ancestor of `ConcurrencyPolicy` (`Allow/Forbid/Replace`), the misfire deadline, and `history_retention.{max_completed_runs, max_failed_runs}`.                                                                         |
| **Prefect** (RRule + cron + interval triggers)                                                                                   | Validated the three-trigger shape (cron + interval + RRULE) as the right operator UX.                                                                                                                                         |
| **Human-readable libraries** (`cronstrue`, `friendly-cron`, `later.js`)                                                          | Inspired `natural_language_hint` + the `parse_natural` tool. Sample translations the manager-agent UX should handle: "every hour", "every weekday at 9am Berlin", "every 2 hours during business hours".                      |

The Scheduled Tasks subsystem deliberately picks **operator-friendly
defaults from each ecosystem** rather than inventing new vocabulary:
operators who have written a GitHub Actions cron or a Kubernetes
CronJob spec should be productive within minutes of seeing the
WebUI / TUI Options dialog.

## Verification points

Implementation milestones MUST cover the following one-line claims
via integration tests. Each is a load-bearing correctness or
operator-facing property.

### Core lifecycle

1. CRUD round-trips a fully populated `ScheduledTask` (every
   `ScheduleTrigger` variant, every `ConcurrencyPolicy`, every
   `MisfirePolicy`) byte-equal through the REST surface.
2. `pause` halts subsequent fires; in-flight runs continue. `resume`
   re-enables fires; missed fires while paused are NOT replayed.
3. `trigger` fires immediately and respects `concurrency_policy`.
4. `delete` soft-deletes (`status = Disabled`); the row is no longer
   considered for firing; `GET /id` still returns it.

### Schedule parsing

5. The cron parser accepts 5-field POSIX cron, aliases (`@daily`,
   etc.), step values, ranges, and lists; rejects `@reboot` and
   6-field seconds.
6. The interval parser accepts `PT2H`, `PT30M`, `P1D`; rejects
   invalid ISO 8601 forms; honors `anchor` when provided.
7. The RRULE parser accepts the documented subset; rejects
   `BYSECOND`; honors `UNTIL` / `COUNT`.
8. `natural_language_hint` round-trips verbatim through CRUD; does
   NOT affect fire computation.
9. The `validate-schedule` endpoint returns the next 5 fires in the
   configured timezone for a sample cron, interval, and RRULE.

### Timezone + jitter

10. A cron schedule `0 9 * * *` with timezone `Europe/Berlin` fires
    at 09:00 Berlin local time across DST transitions: spring-forward
    fires at 10:00 (first valid wall-clock match after the gap);
    fall-back fires once at the first 09:00 match.
11. `jitter_secs` produces a deterministic offset per
    (task_id, base-time) pair; same seed → same offset.

### Concurrency policy

12. `Allow` permits a new run while a previous run is still in
    flight; both runs are recorded.
13. `Forbid` records the new fire as `Skipped(ConcurrencyForbid)`
    when a previous run is still in flight; no task is launched.
14. `Replace` cancels the in-flight previous run (recorded as
    `Replaced`) and launches the new one; both run rows exist.

### Misfire policy

15. Host downtime spanning two missed fires with `RunOnce` produces
    exactly one catch-up fire after the host returns.
16. Same downtime with `RunAll { catch_up_window_secs: 7200 }`
    produces two catch-up runs (both within the window).
17. A missed fire older than `catch_up_window_secs` is recorded as
    `Skipped(Misfire)`.

### History retention

18. `max_completed_runs = 5` keeps only the most recent five
    `Succeeded` rows after the daily reaper runs; older rows are
    deleted.
19. The reaper does NOT delete in-flight (`Running`) rows even if
    they are older than the configured retention.
20. Pruned run rows do NOT delete the underlying regular task
    records.

### Manager-Agent tool surface

21. `manager.scheduled_task.parse_natural("every weekday at 9am
Berlin")` returns the cron `0 9 * * 1-5` with
    `timezone = "Europe/Berlin"`.
22. `manager.scheduled_task.create` from the marketing-hourly
    example yields a working schedule whose first fire matches the
    next top-of-hour.

### CLI integration

23. `ah task --schedule "0 * * * *" --prompt "..."` creates a
    `ScheduledTask` (not a one-off `Task`); subsequent
    `ah scheduled-task list` shows it.
24. `ah scheduled-task runs <id>` returns the persistent run history
    paginated by `--limit`.

### Failure surfaces

25. A scheduled run that fails to place (`NoMatchingExecutor`)
    records `state = Failed` with `failure_reason = "NoMatchingExecutor"`
    and publishes a `ScheduledTaskFailed` notification per
    Notification Routing.
26. A scheduled run that exceeds its own `timeout_secs` is cancelled
    and recorded as `Failed(reason = "Timeout")`.

## Cross-references

- [CLI](CLI.md) — `ah task --schedule`, `ah scheduled-task`
- [REST Service / API](REST-Service/API.md) — task-creation endpoint
- [Delegated-Agent-Layer](Delegated-Agent-Layer.md) — when a
  scheduled run targets a delegated agent
- [Manager-Agent](Manager-Agent.md) — owns scheduled tasks via the
  `manager.scheduled_task.*` tool surface
- [Notification-Routing](Notification-Routing.md) — failure /
  stuck-task alerts
- [Configuration](Configuration.md) — host-side defaults
  (`scheduled_tasks.default_timezone`,
  `scheduled_tasks.jitter_cap_secs`,
  `scheduled_tasks.misfire_lateness_threshold_secs`)
- [Executor-Enrollment § 6.8 Capability Advertisement](Executor-Enrollment.md#68-capability-advertisement) —
  placement at fire time
- [Long-Horizon-Task-Execution](Long-Horizon-Task-Execution.md) —
  downstream machinery for a scheduled run that itself spawns a
  long-horizon task
- [TUI-PRD](TUI-PRD.md) — Scheduled Tasks view + Options dialog
  extensions
- [WebUI-PRD](WebUI-PRD.md) — Scheduled Tasks dashboard view +
  Options dialog extensions

## Planned Changes: Extension-Owned Schedules

☐ Extensions — in particular [enabled practices](Enabled-Practices.md) —
declare `[[schedules]]` templates
([Extensions → `[[schedules]]`](Extensions.md#schedules)) that the server
materialises and retires by reconciliation. The scheduler needs six additions;
everything else (recurrence, misfire, concurrency policy, run history) is reused
unchanged.

1. **Ownership.** A nullable `owner` on `ScheduledTask` and its table: the key
   `(extension, part kind, part id, instantiation scope)` within the tenant —
   the owner key of
   [Enabled Practices](Enabled-Practices.md#practice-owned-server-resources) —
   unique when present. Part kind is always `schedule` here; it is stored so a
   scheduled task and a persistent agent share one key shape and one reconciler,
   and a schedule and a persistent agent that happen to share a part id never
   collide. A task with no owner is manual and is never modified or deleted by
   reconciliation. The API refuses to delete an owned task or to edit its
   recurrence, target, concurrency policy, owner or scope directly (they come
   from the Extension's manifest and options); pause and resume remain allowed.
   A refusal names the owning Extension and the option that controls the field.
2. **Workspace and repository scope.** Honour the already-specified
   `workspace_id`, and add an optional canonical repository, so an owned task is
   instantiated per scope. Today the implementation stores only `org_id` and
   ignores the `workspace_id` filter.
3. **Idempotent upsert by owner key.** Create-or-update keyed by `owner`, so
   reconciliation never duplicates a schedule. A manual task's `(org_id, name)`
   uniqueness is unchanged; owned tasks derive a reserved name from the owner key
   so the two namespaces cannot collide.
4. **Retirement and the fire-time check.** Reconciliation retires an owned task
   (`retired_at`, not deletion and not the `Disabled` soft-delete status) when
   its owner is no longer effective, including when the workspace of its scope
   is deleted from the server; a retired task never fires, keeps its run
   history, and is revived — same id — when the owner becomes effective again.
   The dispatcher additionally re-checks, at fire time, that the owning
   Extension is still effective for the scope, closing the window between a
   configuration change and the next reconciliation. An in-flight run of a
   retired task is cancelled or allowed to finish per the template's
   `on_retire`.
5. **Workflow target.** The implemented target is a tagged union with two
   variants, `task` (a `POST /api/v1/tasks` payload) and `delegated_agent_inbound`.
   A template's task form materializes as `task`, with the scope's workspace and
   repository filled in. A template's `workflow = "<ah-lib reference>"` adds a
   third variant, `workflow`, carrying the workflow reference, the instantiation
   scope and the Extension's resolved options. Its fire creates one task,
   labelled with the workflow and the owner key, that runs the workflow on the
   Generalized Workflow Engine `ah exec` uses — a
   [workflow task](Task-Orchestration-SDK.md#the-tasks-launch-envelope) with no
   session of its own — in a server-managed working copy of the scope's
   repository. No server-side workflow runner exists today: `ah exec` runs the
   engine only on the client, against the caller's checkout in place, so this
   addition includes a server-side runner. The workflow receives the owner key,
   the scope and the resolved options as JSON input. The reference resolves through the ah-lib overlay chain when the
   schedule is materialized; an unresolvable reference fails reconciliation for
   that part with a visible error and creates no row.
6. **Execution principal.** An owned task fires as its Extension's execution
   principal (see
   [Server-Initiated Workflows → Rules](Server-Initiated-Workflows.md#rules-for-server-initiated-work)),
   not as the identity of the host credential the dispatcher posts with today.
   The created task records that principal and the owner key.

Reconciliation runs on configuration-fragment writes and reloads, on Extension
install, update and removal, at server startup, and on a periodic sweep; the full
rules are in
[Enabled Practices → Practice-owned server resources](Enabled-Practices.md#practice-owned-server-resources).

## Planned Changes: Shared Execution Profile

☐ Reference [Execution Profiles](Execution-Profiles.md) for task-launch settings
and admission. Keep recurrence, timezone, misfire, occurrence identity, and
scheduler concurrency semantics here. Existing inline launch fields normalize
compatibly; profile updates do not reset run history or budgets. WebUI uses the
same execution editor as webhook, persistent-agent, and conversation bindings.
