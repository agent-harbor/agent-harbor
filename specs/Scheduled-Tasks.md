---
title: Scheduled Tasks
status: Draft
last_updated: 2026-11-25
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
  expression and have it work. Interval triggers carry a fixed period
  in seconds, and an RRULE-shape subset covers richer recurrence.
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
  (`target_task_id` / `target_session_id`) in the regular task
  store, so the WebUI / TUI / CLI tooling that exists for tasks just
  works.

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

| Existing system                                                                 | How Scheduled Tasks use it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [CLI § ah task create](CLI.md#ah-task-create)                                   | A `task` target's payload carries the same field shape that `ah task create` accepts on the command line. The scheduler posts it to the equivalent REST endpoint on fire.                                                                                                                                                                                                                                                                                                                                                                  |
| [REST § POST /api/v1/tasks](REST-Service/API.md)                                | Every scheduled run goes through the regular task-creation path. The returned task id is recorded on the run row as `target_task_id`. ✓ (WA5) The server creates a `task` target in process through that path's [admission](Execution-Profiles.md#admission): the occurrence is the launch's caller (`schedule`, reference `<schedule>/<run>`), its run is the idempotency key (`scheduled-task-run:<run>`, so a re-dispatched fire recovers its contract instead of launching twice), and `timeout_secs` is the contract's `max-runtime`. |
| [Delegated-Agent-Layer](Delegated-Agent-Layer.md)                               | A scheduled task's `delegated_agent_inbound` target names an `agent_id` to make its run go through a delegated-agent session (workspace template, tool allowlist, draft approval). The Delegated Agent owns content + scope; the Scheduled Task owns the cadence + the prompt.                                                                                                                                                                                                                                                             |
| [Manager-Agent](Manager-Agent.md)                                               | Owns scheduled tasks (CRUD via REST + manager-tool surface). Authors schedule specs conversationally.                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| [Notification-Routing](Notification-Routing.md)                                 | Schedule-misfire alerts, "scheduled task is stuck" notifications, and run-failure reports publish through Notification Routing.                                                                                                                                                                                                                                                                                                                                                                                                            |
| [Sandbox-Profiles](Sandbox-Profiles.md), [Workspaces](Workspaces.md)            | The launched task uses the regular sandbox + workspace primitives. The Scheduled Task only stores references / overrides.                                                                                                                                                                                                                                                                                                                                                                                                                  |
| [Executor-Enrollment § 6.8](Executor-Enrollment.md#68-capability-advertisement) | When a run fires, executor placement uses the same matcher. If no executor matches the task's `requires` features, the run is recorded as failed with the structured `NoMatchingExecutor` reason.                                                                                                                                                                                                                                                                                                                                          |
| [Configuration](Configuration.md)                                               | Planned: schedule-related defaults (default timezone, jitter cap, misfire lateness threshold) in the standard layered config. No `scheduled_tasks.*` key exists today; the lateness threshold is fixed at 300 s and no jitter cap is enforced.                                                                                                                                                                                                                                                                                             |
| [Long-Horizon-Task-Execution](Long-Horizon-Task-Execution.md)                   | A scheduled run that itself spawns a long-horizon manager-agent task uses Long-Horizon machinery downstream unchanged.                                                                                                                                                                                                                                                                                                                                                                                                                     |

## Architecture

```
┌─────────────────────────────────────────────────────────────────────┐
│  Operator / Manager Agent                                            │
│                                                                       │
│  Describes schedule in natural language.                              │
│  Calls manager.scheduled_task.create / pause / trigger / show_runs.   │
│  Or uses ah task create --schedule on the CLI.                        │
└────────────────────────────┬────────────────────────────────────────┘
                             │
                             │   REST: /api/v1/scheduled-tasks
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Scheduled Task Configuration (DB)                                   │
│                                                                       │
│   schedule:  cron | interval | r_rule + timezone + jitter            │
│   target: task payload | delegated-agent inbound                     │
│   concurrency_policy: Allow | Forbid | Replace                       │
│   misfire_policy: run_once | run_all { catch_up_window_secs } | skip │
│   history_retention: max_runs, max_age_days                          │
│   status: Enabled | Paused | Disabled  (+ paused_until)              │
└────────────────────────────┬────────────────────────────────────────┘
                             │
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Scheduler Runtime  (background tokio task per AH host)              │
│                                                                       │
│   - Polls due rows (status = Enabled, next_fire_at <= now).           │
│   - Sleeps until the earliest next_fire_at, the poll interval,        │
│     or a wakeup signal.                                               │
│   - On fire:                                                          │
│      a. Apply concurrency_policy against in-flight runs.              │
│      b. Insert scheduled_task_runs row (state = Pending).             │
│      c. Flip the run row to Running; dispatch the target             │
│         (POST /api/v1/tasks for a task payload).                      │
│      d. Record target_task_id / target_session_id, or Failed +       │
│         error / failure_reason. A task fire's run stays Running       │
│         until its task ends (see Run history).                        │
│      e. Advance next_fire_at to the next occurrence; sleep.           │
│   - On Runner startup, and on a fire later than the threshold:        │
│      a. Per row, evaluate misfire_policy against missed fires.        │
│      b. run_once: dispatch the most recent missed fire; record older │
│         missed fires as Skipped(Misfire).                             │
│      c. run_all: dispatch every missed fire inside                    │
│         catch_up_window_secs; record older ones as Skipped(Misfire). │
│      d. skip: dispatch none; record every missed fire as             │
│         Skipped(Misfire).                                            │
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

A `ScheduleSpec` (`crates/ah-domain-types/src/scheduled_task.rs`)
carries one of three trigger variants plus shared timezone / jitter
fields. The trigger is internally tagged with a snake_case `kind`, so
`RRule` serializes as `"kind": "r_rule"`:

```rust
pub struct ScheduleSpec {
    pub trigger: ScheduleTrigger,
    /// IANA timezone name; defaults to "UTC" when absent.
    #[serde(default = "default_tz")]
    pub timezone: String,
    /// Deterministic per-fire offset in [-jitter_secs/2, +jitter_secs/2];
    /// 0 (the default) disables jitter.
    #[serde(default)]
    pub jitter_secs: u32,
    /// Optional natural-language description authored by the operator or manager agent.
    /// Stored verbatim for display + manager-agent round-tripping; never consulted
    /// for fire computation.
    #[serde(default)]
    pub natural_language_hint: Option<String>,
}

#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    /// `"kind": "cron"`. 5-field POSIX cron (+ `@yearly`, `@daily`, ... aliases),
    /// with the seconds field OFF (matching GitHub Actions / Kubernetes CronJobs).
    /// A trailing Quartz-style year field is tolerated and dropped.
    Cron { expression: String },

    /// `"kind": "interval"`. A fixed period in seconds; `anchor_at` pins the
    /// cadence to a specific instant (`None` = epoch-aligned).
    Interval { every_secs: u64, anchor_at: Option<DateTime<Utc>> },

    /// `"kind": "r_rule"`. RFC 5545 RRULE subset (FREQ + INTERVAL + BYDAY + BYHOUR +
    /// BYMINUTE + BYMONTH + BYMONTHDAY + UNTIL + COUNT).
    RRule { rule: String },

    /// `"kind": "at"`. One-shot: fires once at `at` (an RFC 3339 instant with
    /// an explicit offset), then the task is `Completed`. See below.
    At { at: DateTime<Utc> },
}
```

#### One-shot trigger: `at`

☑ Implemented (2026-11-14, AQ5), for
[Communication-Channels.md EML-REQ3](Communication-Channels.md#eml-req3-every-thread-an-agent-conducts-is-tracked-with-its-next-step-statusapproved).
A fourth trigger, `"kind": "at"` (`At { at: DateTime<Utc> }`), fires once at the
given instant and then leaves the task `Completed`:

```yaml
trigger:
  kind: at
  at: '2026-12-01T09:00:00+01:00' # RFC 3339 with an explicit offset
```

- **The instant.** The wire form is an RFC 3339 timestamp with an explicit
  offset (`...Z` or `+01:00`), stored as the UTC instant it names; a time with
  no offset is rejected (`422`), so the instant never depends on a zone the
  creator did not state. `timezone` plays no part in it. `RRule` with
  `COUNT=1` is not used instead because it cannot say "this instant" in a zone
  the creator did not choose.
- **Creation.** A create or a `PATCH` of `schedule` is refused with `400`
  (`kind: InvalidAt`) when the instant is not in the future (it would never
  fire), lies more than 3650 days ahead, or `jitter_secs` is not `0`.
- **Firing.** `next_fire_at` is the instant until it is handled, then `null`.
  The fire is claimed by the `(scheduled_task_id, fire_at)` unique index like
  any other, so it happens once however many hosts run a Runner. A Runner that
  restarts before the instant still fires it; a host that was down at the
  instant fires it once on return through the misfire policy (`RunOnce`
  catches up the one missed fire, `RunAll` within its window), never twice.
- **Completed.** When the instant is handled, whether the fire ran, failed or
  was skipped by the concurrency policy, the Runner sets `status = Completed`
  in the same write that records the fire. A one-shot held by `pause` or
  `paused_until` through its instant is completed at resume without a fire (a
  hold is not caught up). A `Completed` task is kept with its run history,
  listed like an enabled one, and cannot be paused, resumed, triggered or have
  its schedule, target or status edited (`409 scheduled_task_completed`); a
  request that sets `status` to `Completed` is refused (`400`). `DELETE` is the
  same soft delete as for any task.
- **Surfaces.** `ah task --schedule at:<RFC3339>` and
  `ah scheduled-task validate-schedule --at <RFC3339>`; the manager-agent tools
  apply the same checks.

A follow-up timer on a tracked email thread is one such task (the thread's
`PUT /api/v1/email/threads/{id}/follow-up` creates it with a system payload,
`{"kind": "system.email_follow_up", "threadId": ...}`, which the server's
in-process system-task handler runs when it fires). The reply that cancels it
deletes the task: the same soft delete the `DELETE` route makes, through the
store, because the reply arrives in the mailbox poller and not over REST.

Worked examples:

```yaml
# Every hour, at minute 0 (cron)
trigger:
  kind: cron
  expression: '0 * * * *'
timezone: 'UTC'
jitter_secs: 30

# Every weekday at 9:15 AM Berlin time
trigger:
  kind: cron
  expression: '15 9 * * 1-5'
timezone: 'Europe/Berlin'
jitter_secs: 0
natural_language_hint: 'every weekday at 9:15am Berlin time'

# Every two hours, anchored to a specific start instant
trigger:
  kind: interval
  every_secs: 7200
  anchor_at: '2026-01-01T00:00:00Z'
timezone: 'UTC'
jitter_secs: 120

# RFC 5545 RRULE: first Monday of every month at 09:00 Europe/London
trigger:
  kind: r_rule
  rule: 'FREQ=MONTHLY;BYDAY=1MO;BYHOUR=9;BYMINUTE=0'
timezone: 'Europe/London'
```

#### Cron syntax accepted

- Five fields: minute, hour, day-of-month, month, day-of-week.
- Day-of-week names (`MON`..`SUN`), month names (`JAN`..`DEC`).
- Ranges, step values (`*/15`), and lists (`1,15,30`).
- The day-of-month / day-of-week pair follows POSIX "OR" semantics
  (a match in either field qualifies), matching common cron
  implementations. Operators who need AND semantics use RRULE.
- Predefined aliases: `@yearly`, `@annually`, `@monthly`, `@weekly`,
  `@daily`, `@midnight`, `@hourly` are accepted (mapping to
  canonical expressions). The alias `@reboot` is **explicitly
  rejected** because it has no defined meaning in the AH scheduler
  (the scheduler runs whenever the host is up).
- A 6th field that looks like a year (Quartz) is tolerated: it is
  dropped with a warning.
- The seconds field (Quartz / `cron` rust crate) is **rejected** in
  both the 6-field and the 7-field form — Scheduled Tasks operate at
  one-minute precision per the non-goals.

#### Interval syntax

- The wire form is `every_secs`, a positive number of seconds
  (`0` is rejected when fires are computed). ISO 8601 durations are
  not accepted on the wire; the natural-language parser
  (`"every 2 hours"`) produces `every_secs`.
- Without `anchor_at`, fires occur at the multiples of `every_secs`
  since the Unix epoch; the next fire is the first multiple strictly
  after the cursor.
- With `anchor_at`, fires occur at `anchor_at + N * every_secs` for
  the smallest `N >= 0` placing the time strictly after the cursor
  (`anchor_at` itself when it is still in the future).

#### RRULE syntax (subset)

The accepted RRULE subset matches what Temporal / Prefect / Apache
Airflow expose as portable recurrence rules. The `rule` string may
include or omit a leading `RRULE:` prefix.

- `FREQ` ∈ {`MINUTELY`, `HOURLY`, `DAILY`, `WEEKLY`, `MONTHLY`,
  `YEARLY`}.
- `INTERVAL` (integer, default 1).
- `BYDAY` (e.g. `MO,TU,WE,TH,FR` or `1MO` for "first Monday").
- `BYHOUR`, `BYMINUTE`, `BYMONTH`, `BYMONTHDAY`.
- `UNTIL` (inclusive end) or `COUNT` (number of occurrences). Once
  the rule is exhausted, `next_fire_at` becomes `NULL` and the task
  stops firing; its `status` is unchanged.
- **Anchor.** A rule carries no `DTSTART`. Its anchor is the task's
  `created_at` rounded up to the next whole minute, and an edit of
  `schedule` keeps it. `COUNT` and `INTERVAL` count from the anchor,
  and time-of-day fields the rule leaves unset are taken from it, read
  in `timezone`. `COUNT` counts the rule's occurrences, not runs: an
  occurrence skipped by the concurrency or misfire policy, or passed
  while the task is held, uses one up like a fire. What remains of a
  rule follows from the rule, its anchor and the time, never from run
  history.
- `BYSECOND` is **rejected**.

### Timezone semantics

- `timezone` is an IANA name. The host loads it via the standard
  `chrono-tz` table.
- For `cron` and `r_rule` triggers, the wall-clock fields are
  interpreted in the configured timezone. The runtime converts the
  candidate fire to UTC for sleeping.
- For `interval`, the period is timezone-agnostic; `anchor_at` is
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

A non-zero `jitter_secs` adds an offset in
`[-jitter_secs/2, +jitter_secs/2]` to each computed fire time. The
offset is a SipHash of the scheduled-task ID + fire epoch, so the
jittered fire is deterministic
per (task, base-time) pair (useful for tests and for spreading load
predictably across a fleet of AH hosts).

Bound: implementations cap `jitter_secs` at a host-config limit
(default 3600), and at the shortest interval between two base fires of
the schedule, so jittered fires keep the order of their occurrences.
Larger values are rejected at the REST layer. An occurrence is
identified by its unjittered base instant; the jittered time is only
when it becomes due.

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
    /// Cancel the in-flight previous run and start the new one. The
    /// superseded run is recorded as "Replaced(reason=ConcurrencyReplace)".
    /// Equivalent to Kubernetes CronJobs concurrencyPolicy: Replace.
    Replace,
}
```

The policy serializes as the bare variant name (`"Allow"`, `"Forbid"`,
`"Replace"`) and is stored that way in the `concurrency_policy`
column. A create body that omits it gets `"Allow"`.

"In flight" means `state ∈ {Pending, Provisioning, Running}`. A
`Replace` cancellation goes through the normal task-cancel endpoint
and is recorded.

### Misfire policy

A fire found more than `misfire_lateness_threshold_secs` late is
missed, whether the scheduler was down or a running Runner stalled.
Missed fires need a policy:

```rust
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MisfirePolicy {
    /// `{"kind": "run_once"}`. If any fires were missed, run the most recent
    /// one; older missed fires are recorded as Skipped(Misfire). Sufficient
    /// for most "every hour" cases. Default.
    RunOnce,
    /// `{"kind": "run_all", "catch_up_window_secs": N}`. Catch up every missed
    /// fire due within `catch_up_window_secs` of now; older missed fires are
    /// recorded as Skipped(Misfire). Each catch-up fire is a separate run.
    RunAll { catch_up_window_secs: u64 },
    /// `{"kind": "skip"}`. Run no missed fire; every one is recorded as
    /// Skipped(Misfire), and the next fire is the next occurrence after now.
    Skip,
}
```

`catch_up_window_secs` is required when `run_all` is selected. A
create body that omits `misfire_policy` gets `{"kind": "run_once"}`.

`startingDeadlineSeconds` (Kubernetes CronJobs) is the host
configuration `misfire_lateness_threshold_secs` (default 300 seconds):
a fire later than that is missed and goes to the policy. `Skip` never
runs a missed fire, so a host that comes back up does not fire a run
"for last Tuesday"; `RunOnce` runs the newest missed fire however late
it is. The Runner applies the policy when it starts and whenever it
finds a due fire later than the threshold.

### History retention

```rust
#[derive(Default)]
pub struct HistoryRetention {
    /// Keep at most this many of the most recent terminal runs per task.
    pub max_runs: Option<u32>,
    /// Delete terminal runs whose `created_at` is older than this many days.
    pub max_age_days: Option<u32>,
}
```

Both fields are optional, and a create body that omits
`history_retention` gets `{}` (both `null`). A row is pruned when it
falls outside either window; the count window ranks every terminal
run of the task (`Succeeded`, `Failed`, `Cancelled`, `Skipped`,
`Replaced`) newest-first by `fire_at`. A task with neither field set
keeps its whole history.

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
`delegated_agent_inbound` fire delivers
`{"scope_key": …, "inbound_payload": <inbound_payload_json>, "origin": "scheduled_task"}`
as `POST /api/v1/delegated-agents/{agent_id}/inbound` would and records the
session it reached (`target_session_id`). ✓ (WA5) The server's runner
dispatches every target in process: a `task` through admission, a
`delegated_agent_inbound` through the inbound route's body (the agent's
engagement gateway, then its session), and a cancel through the task-cancel
route's body (`DELETE /api/v1/tasks/{id}`), so no loopback URL, port or
credential is involved. A schedule is a [binding](Execution-Profiles.md#binding-budgets)
(`schedule:<id>`): an occurrence of a schedule whose budget ledger is exhausted
fails with `binding-budget-exhausted` and creates no task. The one-off `override_prompt` of
[`trigger`](#lifecycle-controls) replaces `task_payload_json.prompt`.

☐ **Planned: `workflow`.** [Extension-owned schedules](#planned-changes-extension-owned-schedules)
add a third variant, which does not exist in the code yet:

```rust
    /// `"kind": "workflow"` (planned). The fire creates one workflow task that
    /// runs `workflow_ref` on the Generalized Workflow Engine in a
    /// working copy of `repository` in `workspace_id` (placed as in §5), with
    /// `input_json` (owner key, scope and resolved options) as its input.
    Workflow {
        workflow_ref: String,          // ah-lib reference, resolved at materialization
        workflow_digest: String,       // sha256 of the resolved content, pinned at materialization
        workspace_id: WorkspaceId,
        repository: Option<String>,    // canonical repository; None for workspace scope
        input_json: serde_json::Value,
    },
```

## REST API surface

All endpoints are tenant-scoped: the tenant comes from the request's
tenant context, and an `org_id` in a request body is ignored. A task
or run of another tenant answers `404`, the same as an unknown id.
Authorization (☐ planned) uses the org-context request categories
`scheduled_task.read` (list, get, runs) and `scheduled_task.admin` (every
change: create, update, pause, resume, trigger, cancel a run, delete)
([Organizational-Context.md § Request categories](Organizational-Context.md#request-categories)),
in addition to membership of the schedule's team
([Organizations-and-Teams.md § Membership and Access](Organizations-and-Teams.md#membership-and-access)).
A schedule with no team needs only the grant. A refused call on another
team's schedule answers `404`, as an unknown id does. The Manager-Agent
tools (§ Manager-Agent tool surface) apply the same check for the
principal the Manager acts for.

All field names on this surface are snake_case.

### Scheduled tasks (CRUD)

```
POST   /api/v1/scheduled-tasks                       body: NewScheduledTask → 201 ScheduledTask
GET    /api/v1/scheduled-tasks                       ?include_disabled=&paused=&workspace_id=
                                                     → 200 { "items": [ScheduledTask] }
GET    /api/v1/scheduled-tasks/{id}                  → 200 ScheduledTask
PATCH  /api/v1/scheduled-tasks/{id}                  body: partial NewScheduledTask → 200 ScheduledTask
DELETE /api/v1/scheduled-tasks/{id}                  soft delete (status=Disabled) → 204
```

List query parameters:

| Parameter          | Type | Default | Meaning                                                                          |
| ------------------ | ---- | ------- | -------------------------------------------------------------------------------- |
| `include_disabled` | bool | `false` | Include soft-deleted (`status = Disabled`) rows.                                 |
| `paused`           | bool | absent  | `true` returns only `status = Paused` rows; `false` returns only the other rows. |
| `workspace_id`     | text | absent  | Only the tasks instantiated for this workspace (`ws_<ULID>`).                    |

`NewScheduledTask` body:

| Field                | Type                                 | Default                |
| -------------------- | ------------------------------------ | ---------------------- |
| `name`               | string (unique within the tenant)    | required               |
| `description`        | string or `null`                     | `null`                 |
| `schedule`           | `ScheduleSpec`                       | required               |
| `target`             | `ScheduledTaskSpec`                  | required               |
| `concurrency_policy` | `"Allow"`, `"Forbid"` or `"Replace"` | `"Allow"`              |
| `misfire_policy`     | `MisfirePolicy`                      | `{"kind": "run_once"}` |
| `history_retention`  | `HistoryRetention`                   | `{}`                   |
| `status`             | `ScheduledTaskStatus`                | `"Enabled"`            |
| `paused_until`       | RFC 3339 timestamp or `null`         | `null`                 |
| `timeout_secs`       | integer seconds or `null`            | `null` (no timeout)    |
| `notify_on_failure`  | bool                                 | `false`                |

```json
{
  "name": "marketing-hashtag-hourly",
  "description": "Reply to dev hashtags every hour per marketing AGENTS.md",
  "schedule": {
    "trigger": { "kind": "cron", "expression": "0 * * * *" },
    "timezone": "UTC",
    "jitter_secs": 60,
    "natural_language_hint": "every hour"
  },
  "target": {
    "kind": "delegated_agent_inbound",
    "agent_id": "<da-marketing-id>",
    "scope_key": "hashtag:#dev",
    "inbound_payload_json": {
      "body": "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md."
    }
  },
  "concurrency_policy": "Forbid",
  "misfire_policy": { "kind": "run_once" },
  "history_retention": { "max_runs": 200, "max_age_days": 30 }
}
```

A duplicate `name` within the tenant answers `409` with
`"error": "scheduled_task_duplicate_name"`; an unknown `kind` or enum
value is rejected by the JSON extractor with `422`.

The `ScheduledTask` returned by every endpoint above is the request
fields plus server-maintained ones:

| Field                       | Type                                                 | Meaning                                                                           |
| --------------------------- | ---------------------------------------------------- | --------------------------------------------------------------------------------- |
| `id`                        | string (UUIDv7)                                      | Allocated on create.                                                              |
| `org_id`                    | string                                               | The caller's tenant.                                                              |
| `status`                    | `"Enabled"`, `"Paused"`, `"Disabled"`, `"Completed"` | `Disabled` is the soft-delete state; `Completed` is a one-shot (`at`) that fired. |
| `next_fire_at`              | RFC 3339 or `null`                                   | Scheduler bookkeeping; `null` when not yet computed or exhausted.                 |
| `last_fire_at`              | RFC 3339 or `null`                                   | Due time of the most recent fire.                                                 |
| `last_run_state`            | `RunState` or `null`                                 | State of the most recent run.                                                     |
| `consecutive_failure_count` | integer                                              | Consecutive failing terminal runs.                                                |
| `created_at`, `updated_at`  | RFC 3339                                             |                                                                                   |

`PATCH` accepts a partial body; fields not present are unchanged.
For `description`, `paused_until` and `timeout_secs`, an explicit
`null` clears the stored value.

### Lifecycle controls

```
POST   /api/v1/scheduled-tasks/{id}/pause                no body → 200 ScheduledTask
POST   /api/v1/scheduled-tasks/{id}/resume               no body → 200 ScheduledTask
POST   /api/v1/scheduled-tasks/{id}/trigger              body: { "override_prompt"?: string, "labels"?: [string] }
                                                         → 200 { "run": ScheduledTaskRun, … }
```

- `pause` — sets `status = Paused`; no further fires until resumed.
  In-flight runs continue. Pausing a paused task is a no-op.
- `resume` — sets `status = Enabled`, clears `paused_until`, and
  recomputes `next_fire_at` from the current wall clock (no catch-up
  of fires that would have happened while paused — that semantics is
  the misfire policy, which applies to _host_ downtime only).
  Resuming an enabled task is a no-op.
- `trigger` — fires immediately, regardless of schedule. Subject to
  the same `concurrency_policy`. An optional `override_prompt` lets
  the operator run the schedule once with a one-off prompt without
  editing the stored `target`. The handler inserts a `Pending` run
  with `fire_at = now`; when `override_prompt` or `labels` is given it
  also writes a `scheduled_task_run_extras` row and sets the run's
  `metadata_json` to
  `{"override_prompt_id": "<extras id>", "labels": [...], "trigger_origin": "rest"}`
  (otherwise `{"trigger_origin": "rest"}`). Under `Replace`, the
  response adds `replaced_count` and `replaced_run_ids` for the
  in-flight runs it flipped to `Replaced`. Under `Forbid` with a run
  in flight, it records a `Skipped(ConcurrencyForbid)` run and answers
  `409` with
  `{"error": "concurrency_forbid", "kind": "concurrency_forbid", "detail": …, "run": ScheduledTaskRun}`.

### Run history

```
GET    /api/v1/scheduled-tasks/{id}/runs                 ?since=&state=&limit=
                                                         → 200 { "items": [ScheduledTaskRun] }
GET    /api/v1/scheduled-tasks/{id}/runs/{run_id}        → 200 ScheduledTaskRun
POST   /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel no body → 200 ScheduledTaskRun
```

`GET runs` returns the most recent runs (subject to
`history_retention`), newest `fire_at` first. Query parameters:

| Parameter | Type               | Default | Meaning                                                        |
| --------- | ------------------ | ------- | -------------------------------------------------------------- |
| `since`   | RFC 3339 timestamp | absent  | Only runs whose `created_at >= since`.                         |
| `state`   | `RunState` tag     | absent  | Case-sensitive (`Running`, `Skipped`, …); unknown tag → `400`. |
| `limit`   | integer            | `50`    | Capped at `500`.                                               |

Each row (`ScheduledTaskRun`) carries:

```json
{
  "id": "0199a6c2-7e1d-7c3a-9a51-3f0e2b8d4c11",
  "scheduled_task_id": "0199a6c0-1b2f-7d40-8e7a-5c9d0f1e2a33",
  "org_id": "<tenant-id>",
  "fire_at": "2026-06-09T09:00:00Z",
  "started_at": "2026-06-09T09:00:14Z",
  "ended_at": "2026-06-09T09:00:15Z",
  "state": "Succeeded",
  "target_session_id": null,
  "target_task_id": "<task-id>",
  "error": null,
  "skipped_reason": null,
  "failure_reason": null,
  "metadata_json": null,
  "created_at": "2026-06-09T09:00:14Z"
}
```

- `target_task_id` is set by a `task` fire, `target_session_id` by a
  `delegated_agent_inbound` fire.
- `error` is free text for a failed dispatch.
- `skipped_reason` is `"ConcurrencyForbid"` or `"Misfire"` on
  `Skipped` rows and `"ConcurrencyReplace"` on `Replaced` rows.
- `failure_reason` is `"NoMatchingExecutor"` or `"Timeout"` on
  `Failed` rows that have a structured cause.
- `metadata_json` is an open object: the dispatch response, the
  trigger pointer above, or `{"catch_up": true}` on a misfire
  catch-up.

`POST /runs/{run_id}/cancel` cancels the underlying task (if still in
flight); the run row updates to `Cancelled` with `ended_at = now`. A
run that is already terminal is returned unchanged.

The `state` enum serializes as the bare variant name, and the same
string is stored in the `state` column:

```rust
pub enum RunState {
    Pending,        // claimed by the scheduler, not yet dispatched
    Provisioning,   // reserved: dispatcher preparing the downstream task; no code path sets it today
    Running,        // dispatched; a `task` fire's run stays here until its task ends
    Succeeded,      // a `task` fire's task succeeded; a `delegated_agent_inbound` fire's inbound was accepted
    Failed,         // the dispatch failed, its task failed, crashed or ended with no outcome, or the run exceeded timeout_secs
    Cancelled,      // operator-initiated termination
    Skipped,        // never dispatched: Forbid, or a missed fire outside the misfire window
    Replaced,       // concurrency_policy = Replace superseded this one
}
```

A `task` fire's run stays `Running` while its task runs and ends with
the task's outcome, read from the statuses of the task's sessions once
every one of them is terminal (a task with no session ends with its own
status):

- `Failed` if any session is `failed` or `interrupted`, with an `error`
  that counts each (`downstream task <id>: 1 of 2 session(s) interrupted`).
  A failed run of a task with `notify_on_failure` publishes
  `ScheduledTaskFailed`.
- otherwise `Cancelled` if any session is `stopped` or `cancelled`. No
  notification is published.
- otherwise `Succeeded` if at least one session carries the outcome
  succeeded ([Terminal Outcome](Glossary.md): `finished` and `reclaimed`
  carry none and count for nothing here).
- otherwise `Failed`, with an `error` that says no session carries an
  outcome: a run is never green because its sessions went quiet. A failed run of a task with `notify_on_failure` publishes
  `ScheduledTaskFailed`.

A `delegated_agent_inbound` fire's run ends `Succeeded` when the inbound
is accepted, with the session it reached recorded as `target_session_id`.
The delegated session's later work is not part of the run, so the
concurrency policy, `cancel-run` and `timeout_secs` do not govern it.

_Operator decision, 2026-11-13:_ **a crashed scheduled run still
alerts.** An `interrupted` session is one whose execution was lost and
that nobody stopped: its agent crashed, or a reboot or logout killed it
([Session-Activity-States.md § How an execution ends](Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12)).
The session can be resumed, but the schedule's owner did not get the
run's work, so the run is a failure. Only a stop or cancel that someone
chose (the operator, a manager or a policy: `stopped`, `cancelled`) ends
a run silently as `Cancelled`.

What this changes for a schedule with `notify_on_failure`:

- A crash keeps alerting. Until the session-ending decisions of
  2026-11-12 a crash recorded the session `failed`; since then it records
  `interrupted`, for which this decision fails the run.
- A lost execution now alerts where it used to be silent. A reboot or a
  logout (since 2026-11-12), a signal the recorder did not send, a
  recorder that vanished, or a daemon restart that finds the session still
  running (the daemon's startup mark; these since NI-OD5, 2026-11-10, and
  `stopped` before it) records `interrupted`, which ended the run
  `Cancelled` and now fails it.
- A run is read once. A run that failed because its session was
  interrupted stays `Failed`, and its alert stands, when the session is
  resumed later and then completes; the resumed execution does not reopen
  the run.

_Operator decision, 2026-11-14:_ **a daemon restart that ends an
in-flight scheduled run fails it and alerts, the same as a crash.** The
daemon's startup mark records the session it finds still running
`interrupted`, and the run takes that outcome like any other: `Failed`,
with `ScheduledTaskFailed` when the task has `notify_on_failure`. This
holds for a restart the operator ran on purpose too, because a restart
is not a decision to stop the session. Only the operator's own stop or
cancel of the session or the run ends it silently.

### Convenience endpoints

```
GET    /api/v1/scheduled-tasks/{id}/next-fires           ?count=5     compute upcoming fires (dry-run)
                                                                       → 200 [RFC 3339 UTC timestamp]
POST   /api/v1/scheduled-tasks/validate-schedule         body: { "schedule": ScheduleSpec,
                                                                 "after"?: RFC 3339, "count"?: integer }
                                                                       parses + computes the next fires;
                                                                       useful for the WebUI / TUI Options dialog
                                                                       → 200 { "parsed": ScheduleSpec,
                                                                               "next_fires": [RFC 3339] }
```

`count` defaults to 5 and is capped at 100; `after` defaults to now.

`validate-schedule` is the dry-run hook that the WebUI / TUI use when
the operator types a cron expression — the server returns the parsed
schedule + a preview of the next five fires, computed in the
configured timezone and returned as UTC instants, so the operator
sees "did I write this right?" without saving. A schedule that does
not parse answers `400` with
`{"error": "scheduled_task_schedule_invalid", "kind": …, "detail": …}`.

## Database schema

The SQLite schema (`crates/ah-local-db/migrations/20260921000001_genesis.up.sql`):

```sql
CREATE TABLE scheduled_tasks (
    id                          TEXT PRIMARY KEY,         -- UUIDv7
    org_id                      TEXT NOT NULL,
    name                        TEXT NOT NULL,
    description                 TEXT,
    status                      TEXT NOT NULL,            -- 'Enabled' | 'Paused' | 'Disabled'
    paused_until                TEXT,                     -- RFC3339 or NULL
    schedule_spec_json          TEXT NOT NULL,            -- ScheduleSpec JSON
    target_spec_json            TEXT NOT NULL,            -- ScheduledTaskSpec JSON
    concurrency_policy          TEXT NOT NULL,            -- 'Allow' | 'Forbid' | 'Replace'
    misfire_policy_json         TEXT NOT NULL,            -- MisfirePolicy JSON
    history_retention_json      TEXT NOT NULL,            -- HistoryRetention JSON
    next_fire_at                TEXT,                     -- scheduler bookkeeping
    last_fire_at                TEXT,
    last_run_state              TEXT,                     -- RunState JSON tag or NULL
    consecutive_failure_count   INTEGER NOT NULL DEFAULT 0,
    created_at                  TEXT NOT NULL,
    updated_at                  TEXT NOT NULL,
    timeout_secs                INTEGER,
    notify_on_failure           INTEGER NOT NULL DEFAULT 0,
    team_id                     TEXT,
    UNIQUE (org_id, name)
);
CREATE INDEX ix_scheduled_tasks_due
    ON scheduled_tasks (status, next_fire_at)
    WHERE status = 'Enabled';
CREATE INDEX ix_scheduled_tasks_tenant ON scheduled_tasks (org_id);
CREATE INDEX idx_scheduled_tasks_team ON scheduled_tasks (org_id, team_id);

CREATE TABLE scheduled_task_runs (
    id                  TEXT PRIMARY KEY,
    scheduled_task_id   TEXT NOT NULL,
    org_id              TEXT NOT NULL,
    fire_at             TEXT NOT NULL,
    started_at          TEXT,
    ended_at            TEXT,
    state               TEXT NOT NULL,            -- RunState JSON tag
    target_session_id   TEXT,                     -- if Spawned a session
    target_task_id      TEXT,                     -- if produced a workspace task
    error               TEXT,
    metadata_json       TEXT,
    created_at          TEXT NOT NULL,
    skipped_reason      TEXT,
    failure_reason      TEXT,
    team_id             TEXT,
    UNIQUE (scheduled_task_id, fire_at),
    FOREIGN KEY (scheduled_task_id) REFERENCES scheduled_tasks (id) ON DELETE CASCADE
);
CREATE INDEX ix_scheduled_task_runs_state
    ON scheduled_task_runs (state)
    WHERE state IN ('Pending', 'Provisioning', 'Running');
CREATE INDEX ix_scheduled_task_runs_task
    ON scheduled_task_runs (scheduled_task_id, fire_at DESC);

-- One-off dispatch extras written by POST .../trigger.
CREATE TABLE scheduled_task_run_extras (
    id              TEXT PRIMARY KEY,         -- UUIDv7
    run_id          TEXT NOT NULL,
    org_id          TEXT NOT NULL,
    override_prompt TEXT,
    labels_json     TEXT,                     -- JSON array of strings
    created_at      TEXT NOT NULL,
    team_id         TEXT,
    UNIQUE (run_id),
    FOREIGN KEY (run_id) REFERENCES scheduled_task_runs (id) ON DELETE CASCADE
);
CREATE INDEX ix_run_extras_tenant ON scheduled_task_run_extras (org_id);

-- Cross-host wakeup queue: REST writes a row on PATCH / pause / resume /
-- trigger; the first Runner to drain a row on its next poll marks it consumed.
CREATE TABLE scheduled_tasks_wakeup_signals (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id              TEXT NOT NULL,
    scheduled_task_id   TEXT,                     -- nullable: global wakeup targets all tasks.
    kind                TEXT NOT NULL,            -- 'patch' | 'pause' | 'resume' | 'trigger'
    created_at          TEXT NOT NULL,            -- RFC3339
    consumed_at         TEXT,                     -- RFC3339, set when a Runner has observed + acted on the signal.
    team_id             TEXT
);
CREATE INDEX ix_st_wakeup_unconsumed
    ON scheduled_tasks_wakeup_signals (org_id, created_at)
    WHERE consumed_at IS NULL;
```

The Postgres schema (`crates/ah-local-db/migrations/postgres/20260921000001_genesis.up.sql`)
has the same columns as lower-case `text` / `integer` types, plus a
`tenant_id text NOT NULL` column on all four tables that a trigger
keeps equal to `org_id` (checked by a `CHECK` constraint). It adds
`UNIQUE (tenant_id, name)` on `scheduled_tasks`, a `tenant_id` index
beside each `org_id` index (`ix_scheduled_tasks_tenant`,
`ix_run_extras_tenant`, `ix_st_wakeup_unconsumed_tenant`; the
`org_id` ones are `ix_scheduled_tasks_org`, `ix_run_extras_org` and
`ix_st_wakeup_unconsumed`), and a `bigint` wakeup-signal `id` drawn
from `scheduled_tasks_wakeup_signals_id_seq`.

Complex fields are stored as JSON text in the `*_json` columns, the
same convention as the delegated-agent schema (per the F.1 milestone
learnings): postcard cannot round-trip serde adjacently-tagged enums
without an envelope; JSON tolerates every shape and stays dev-tool
inspectable. Timestamps are RFC 3339 text. Enum columns (`status`,
`concurrency_policy`, `state`, `last_run_state`) hold the bare variant
name, identical to the JSON serialization.

## Manager-Agent tool surface

The Manager Agent gets tools namespaced `manager.scheduled_task.*` that
perform the REST endpoints' operations in-process, directly on the
scheduled-task store (`crates/ah-scheduled-tasks-tools`), not over REST:

| Tool                                   | Purpose                                                                  |
| -------------------------------------- | ------------------------------------------------------------------------ |
| `manager.scheduled_task.create`        | Create from a structured body or from a natural-language description.    |
| `manager.scheduled_task.list`          | List the tenant's scheduled tasks.                                       |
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
small grammar; it returns `{"spec": ScheduleSpec, "human_echo": …,
"next_fires": [...]}`: the proposed `ScheduleSpec`, a human-readable
echo (`"Runs every Monday at 9:00 AM Europe/Berlin time"`) and the
next five fires as UTC instants.

## Scheduler runtime

The scheduler is a singleton background tokio task per AH host:

```rust
pub async fn run(store: Arc<ScheduledTaskStore>, clock: Arc<dyn Clock>, ...) -> Result<()> {
    loop {
        let now = clock.now();
        let due = store.due_now(now).await?;
        for row in due {
            if now - row.next_fire_at > misfire_lateness_threshold {
                apply_misfire_policy(&row, now).await?; // advances next_fire_at
                continue;
            }
            // concurrency policy
            match row.concurrency_policy {
                Allow => spawn_fire(row, /* allow_concurrent */ true).await?,
                Forbid => {
                    if has_in_flight_run(&row).await? {
                        // A skipped fire still advances next_fire_at below.
                        record_skip(&row, "ConcurrencyForbid").await?;
                    } else {
                        spawn_fire(row, /* allow_concurrent */ false).await?;
                    }
                }
                Replace => {
                    cancel_in_flight_runs(&row).await?;
                    spawn_fire(row, /* allow_concurrent */ false).await?;
                }
            }
            store.advance_next_fire(&row).await?;
        }
        let sleep_until = store.earliest_next_fire().await?;
        sleep_until_or_signal(sleep_until).await;
    }
}
```

`due_now` returns rows where `status = 'Enabled' AND next_fire_at <= now
AND (paused_until IS NULL OR paused_until <= now)`.

`advance_next_fire` moves `next_fire_at` to the occurrence after the
one just handled, enumerated from that occurrence's base instant, never
from `now`. A Runner that wakes late therefore meets every occurrence it
missed, in order, and the misfire policy decides which of them run; two
occurrences due in the same tick are not coalesced.

**Wakeups.** The Runner re-polls every 5 seconds by default. A
`PATCH`, `pause`, `resume` or `trigger` also wakes a co-located
Runner in-process and inserts a `scheduled_tasks_wakeup_signals` row
(`kind` = `patch` / `pause` / `resume` / `trigger`) that Runners on
other hosts drain on their next poll; after observing a wakeup a
Runner polls every 50 ms for one second. Consumed signal rows are
deleted after 24 hours.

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
deleting old `scheduled_task_runs` rows. Run rows still in flight
(`Pending`, `Provisioning`, `Running`) are not deleted regardless of age.

## CLI surface

`ah task create --schedule <SPEC>` upgrades the regular `ah task create`
flow into a scheduled-task creation. See
[CLI § Scheduled Tasks](CLI.md#scheduled-tasks) for the full surface.

In summary:

```text
ah task create --schedule "0 * * * *" --schedule-timezone "UTC" --prompt "..."
ah task create --schedule "@daily" --schedule-timezone "Europe/Berlin" --prompt "..."
ah task create --schedule "every:7200" --schedule-jitter 60 --prompt "..."
ah task create --schedule "rrule:FREQ=WEEKLY;BYDAY=MO" --prompt "..."
ah scheduled-task list [--include-disabled] [--paused <true|false>]
ah scheduled-task show <ID>
ah scheduled-task pause <ID>
ah scheduled-task resume <ID>
ah scheduled-task trigger <ID> [--override-prompt "..."] [--labels <LABEL>]
ah scheduled-task delete <ID>
ah scheduled-task runs <ID> [--state Running|...] [--since <RFC3339>] [--limit <N>]
ah scheduled-task cancel-run <ID> <RUN_ID>
ah scheduled-task validate-schedule (--cron <EXPR> | --interval-secs <SECS> | --rrule <RULE>)
                                    [--timezone <TZ>] [--jitter <SECS>] [--count <N>]
```

`--schedule` takes a cron expression or alias, `every:<SECS>` for an
interval trigger, or `rrule:<RULE>` for an RRULE trigger. The other
scheduling flags of `ah task` are `--schedule-concurrency`
(`allow` | `forbid` | `replace`, default `allow`), `--schedule-misfire`
(`runonce` | `runall:<WINDOW_SECS>`, default `runonce`),
`--schedule-timeout-secs`, `--schedule-notify-on-failure` and
`--schedule-name`.

## Worked examples

### Marketing agent monitoring hashtags every hour

```json
{
  "name": "marketing-hashtag-hourly",
  "description": "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md.",
  "schedule": {
    "trigger": { "kind": "cron", "expression": "0 * * * *" },
    "timezone": "UTC",
    "jitter_secs": 60,
    "natural_language_hint": "every hour"
  },
  "target": {
    "kind": "delegated_agent_inbound",
    "agent_id": "<acme-mastodon-growth-id>",
    "scope_key": "hashtag:#dev",
    "inbound_payload_json": {
      "body": "Review tweets posted in the last hour with the configured hashtag and reply per the marketing AGENTS.md."
    }
  },
  "concurrency_policy": "Forbid",
  "misfire_policy": { "kind": "run_once" },
  "history_retention": { "max_runs": 200, "max_age_days": 30 }
}
```

The Manager Agent authors this from chat:

> "Set up a marketing hourly hashtag scan."

The manager calls
`manager.scheduled_task.parse_natural("every hour")` → server returns
the trigger `{"kind": "cron", "expression": "0 * * * *"}`. The manager calls
`manager.scheduled_task.create` with the body above. Subsequent
runs each fire a fresh delegated-agent session per the existing
F-phase machinery.

### Daily summary at 9am Berlin

```json
{
  "name": "daily-news-summary-berlin",
  "schedule": {
    "trigger": { "kind": "cron", "expression": "0 9 * * *" },
    "timezone": "Europe/Berlin",
    "jitter_secs": 0,
    "natural_language_hint": "every day at 9am Berlin time"
  },
  "target": {
    "kind": "task",
    "task_payload_json": {
      "prompt": "Summarize yesterday's product news from the configured RSS feeds and post a Markdown digest to the operator's chat channel.",
      "repo": { "mode": "git", "url": "https://github.com/acme/ops.git", "branch": "main" },
      "runtime": { "type": "local" },
      "agents": [{ "software": "claude", "model": "sonnet" }],
      "delivery": { "mode": "patch" },
      "output": { "format": "text", "flavor": "native" },
      "labels": { "channel": "research" }
    }
  },
  "concurrency_policy": "Allow",
  "misfire_policy": { "kind": "run_all", "catch_up_window_secs": 21600 }
}
```

If the AH host is offline overnight and comes back at 09:35 Berlin,
`run_all` with `catch_up_window_secs: 21600` triggers one catch-up fire for the 09:00 fire (still
within the six-hour window), then resumes normal cadence for the
next day's 09:00 fire.

### Periodic web-site visit

```json
{
  "name": "competitor-headlines-2h",
  "schedule": {
    "trigger": { "kind": "interval", "every_secs": 7200, "anchor_at": null },
    "timezone": "UTC",
    "jitter_secs": 300,
    "natural_language_hint": "every 2 hours"
  },
  "target": {
    "kind": "task",
    "task_payload_json": {
      "prompt": "Visit the configured competitor URLs; surface relevant headlines for the operator's review queue.",
      "repo": { "mode": "none" },
      "runtime": { "type": "local" },
      "agents": [{ "software": "claude", "model": "sonnet" }],
      "output": { "format": "text", "flavor": "native" },
      "labels": { "channel": "research" }
    }
  },
  "concurrency_policy": "Replace",
  "misfire_policy": { "kind": "run_once" }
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
| **Quartz Scheduler / Jenkins** (calendar-based + tag-based)                                                                      | Inspired the trailing year-field tolerance in cron parsing (dropped, with a warning) so Quartz expressions paste without surprise.                                                                                            |
| **Temporal Schedule API** (`Cron` + `Interval` + signal triggers, `OverlapPolicy`, `CatchupWindow`)                              | Direct ancestor of `ConcurrencyPolicy` (Temporal's `OverlapPolicy::Skip/BufferOne/CancelOther/AllowAll` mapped down to `Forbid/Replace/Allow`) and `MisfirePolicy::RunAll.catch_up_window_secs` (≈ Temporal's CatchupWindow). |
| **Apache Airflow** (DAG schedule, presets, timezone)                                                                             | Adopted the alias convention (`@daily`, `@hourly`, etc.) and the IANA timezone semantics. Catchup-on-startup is Airflow's `catchup` DAG arg.                                                                                  |
| **Kubernetes CronJobs** (`concurrencyPolicy`, `startingDeadlineSeconds`, `successfulJobsHistoryLimit`, `failedJobsHistoryLimit`) | Direct ancestor of `ConcurrencyPolicy` (`Allow/Forbid/Replace`), the misfire deadline, and `history_retention.max_runs`.                                                                                                      |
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
6. The interval trigger fires every `every_secs` seconds and honors
   `anchor_at` when provided; `every_secs = 0` is rejected; the
   natural-language parser turns "every 2 hours" into `every_secs = 7200`.
7. The RRULE parser accepts the documented subset; rejects
   `BYSECOND`; honors `UNTIL` / `COUNT`.
8. `natural_language_hint` round-trips verbatim through CRUD; does
   NOT affect fire computation.
9. The `validate-schedule` endpoint returns the next 5 fires in the
   configured timezone for a sample cron, interval, and RRULE.

### Timezone + jitter

10. A time inside a spring-forward gap fires once, at the first valid
    wall-clock time after the gap (`30 2 * * *` in `Europe/Berlin` on
    2026-03-29 fires at 01:00Z); a time repeated at fall-back fires
    once, at its first instant (`30 1 * * *` in `America/New_York` on
    2026-11-01 fires at 05:30Z); a time outside both keeps its wall
    clock (`0 9 * * *` in `Europe/Berlin` fires at 07:00Z on
    2026-03-29 and at 08:00Z on 2026-10-25).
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

18. `max_runs = 5` keeps only the most recent five terminal rows
    after the daily reaper runs; older rows are deleted.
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

23. `ah task create --schedule "0 * * * *" --prompt "..."` creates a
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
27. A scheduled run whose task's agent crashes, or whose session a
    daemon restart's startup mark ends (either way the session ends
    `interrupted`), records `state = Failed` and, with
    `notify_on_failure`, publishes `ScheduledTaskFailed`; a run whose
    session the operator stopped or cancelled records `Cancelled` and
    publishes nothing (§ Run history, operator decisions of 2026-11-13
    and 2026-11-14).

## Cross-references

- [CLI](CLI.md) — `ah task create --schedule`, `ah scheduled-task`
- [REST Service / API](REST-Service/API.md) — task-creation endpoint
- [Delegated-Agent-Layer](Delegated-Agent-Layer.md) — when a
  scheduled run targets a delegated agent
- [Manager-Agent](Manager-Agent.md) — owns scheduled tasks via the
  `manager.scheduled_task.*` tool surface
- [Notification-Routing](Notification-Routing.md) — failure /
  stuck-task alerts
- [Configuration](Configuration.md) — planned host-side defaults
  (`scheduled_tasks.default_timezone`,
  `scheduled_tasks.jitter_cap_secs`,
  `scheduled_tasks.misfire_lateness_threshold_secs`); none is read today
- [Executor-Enrollment § 6.8 Capability Advertisement](Executor-Enrollment.md#68-capability-advertisement) —
  placement at fire time
- [Long-Horizon-Task-Execution](Long-Horizon-Task-Execution.md) —
  downstream machinery for a scheduled run that itself spawns a
  long-horizon task
- [TUI-PRD](TUI-PRD.md) — Scheduled Tasks view + Options dialog
  extensions
- [WebUI-PRD](WebUI-PRD.md) — Scheduled Tasks dashboard view +
  Options dialog extensions
- [Browser-Command § On a schedule](Browser-Automation/Browser-Command.md#on-a-schedule)
  and [Extensions § Health checks (SP3)](Extensions.md#health-checks-sp3) —
  not a scheduled task: the real-site suite and the installed site packs'
  health checks (SITE-REQ5) run a local `ah browser` command, which refuses
  to run inside an agent session, so their schedule is the operator's
  per-user supervisor job, not this scheduler. What a broken workspace pack
  raises is a task **draft** for its workspace, launched by a person, not a
  scheduled task.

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
   session of its own — in a working copy of the scope's repository. The server
   orchestrates the task and its execution is placed like a `workflow`
   operation's: on the server's own executor, and on a hosted deployment on one
   of the organization's executors, never on the server
   ([Graph Workflows → Shared operation API](Graph-Workflows.md#shared-operation-api)).
   The workflow receives the owner key, the scope and the resolved options as
   JSON input. The reference resolves through the ah-lib overlay chain when the
   schedule is materialized, and the row pins the content digest it resolved
   to; every fire runs that pin until the next materialization. An
   unresolvable reference fails reconciliation for that part with a visible
   error and creates no row.
6. **Execution principal.** An owned task fires as its Extension's execution
   principal (see
   [Server-Initiated Workflows → Rules](Server-Initiated-Workflows.md#rules-for-server-initiated-work)),
   not as the identity of any host credential (the dispatcher posts with none
   today).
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

## Planned Changes: Visually Defined Graph Workflows and Executive / CEO Trajectory Reviews

☐ A Scheduled Task's `workflow` target (§5 above) can point to a registered revision
of a **visually defined [Graph Workflow](Graph-Workflows.md)**, authored in the WebUI or
exported to the repository and registered
([Graph authoring lifecycle](Graph-Workflows.md#graph-authoring-lifecycle)); a
repository file alone does not authorize execution. The schedule pins the revision when
it is created or edited, as a trigger binding does
([Trigger Bindings → Authority, revisions, and replay](Trigger-Bindings.md#authority-revisions-and-replay)),
and every occurrence runs that pin. Because Graph Workflows
compose `session`, `script`, `integration`, `workflow`, and `wait` operations over the
shared durable operation API, a scheduled run can execute a multi-stage pipeline with
**arbitrary gates** — including human approval gates, CI/verification script gates
(`script`), and metric/threshold gates. A human approval gate is a `wait` on a
feedback request that presents the proposed action and its digest, followed by a
condition on the recorded answer: only an `approve` decision, from a person the
workflow names as an approver, for the digest the request presented, reaches the
gated write. A `reject`, any other answer, a timeout, a withdrawal, a cancelled
run or a proposal whose digest has changed since the request takes the
non-approval branch. Receiving an answer is not approval.

The flagship scheduled workflow pattern is the **CEO / Executive Trajectory Review**
([Manager-Agent.md → Executive / CEO Scheduled Trajectory Reviews](Manager-Agent.md#executive-ceo-scheduled-trajectory-reviews-and-premise-invalidation-rewind)):

1. **Ingest external signals (`script` / `integration` nodes)**: Collect new user
   feedback, support and issue-tracker inflows, release/telemetry metrics, and curated
   external/market news since the last run's Git-recorded checkpoint.
2. **Evaluate external signals against internal trajectory (`session` node forking `@fleet-manager`)**:
   Fork the canonical `@fleet-manager` session (which already holds the **Workspace
   Index**, **Manager Behavior Files**, and **Manager Journal** in its warm cache,
   `FM-REQ22`..`FM-REQ25`) with `ah-lib/agents/manager/Executive-Trajectory-Review.md`.
   The fork reads the relevant specs, issues, and active milestone plans (`FM-REQ26`)
   to judge whether current development lines match external reality and strategic
   priorities.
3. **Gate high-blast-radius changes (`wait` / policy gate node)**: Guided by
   `.ah/autonomy.md` (`FM-REQ30`) and the workflow's configured gates, routine issue
   triage and Manager Journal entries proceed immediately, while major strategic pivots
   can either land with post-hoc **Undo / Request Changes** visibility (`FM-REQ29`) or
   pause at a human approval gate node.
4. **Persist all state in Git (`VCS-first persistence`)**: Every artifact produced by
   the scheduled workflow — strategic memos (`strategy/`), triaged issues (`issues/`),
   proposed `<NS>-REQ<n>` requirement/spec changes (`specs/`), milestone priority updates
   (`milestones/*.milestones.org`), premise-invalidated branch rewinds
   (`ah session rewind`, `FM-REQ31`), and the executive summary entry in
   `.ah/manager-journal/` — is committed to Git so the entire company trajectory has an
   auditable version-control trail.

## Planned Changes: Away-Hours Work

☐ Proposed 2026-11-25 ([Away-Hours.md](Fleet-Balance/Away-Hours.md)). When
compute or inference goes unused while the operator is away, the
`operator.away_work` remedy asks the fleet manager to set up away-hours work,
and a scheduled task is one of the building blocks it may choose
([`ah-lib/guides/Away-Hours-Work.md`](../ah-lib/guides/Away-Hours-Work.md)).
Nothing in the scheduler changes; this section says how the two relate.

- **Time against presence.** A schedule fires at a time; the
  `fleet.away_spare` condition holds while the operator is away and capacity
  is spare. For an operator with regular hours, a schedule in their timezone
  (`Forbid` concurrency, misfire `skip`) is the simpler and more predictable
  choice; for irregular hours, weekends and travel, a trigger binding on the
  condition covers what a calendar cannot.
- **The away check.** A scheduled away-hours task's first step reads
  `GET /api/v1/fleet/away` and ends when the state is `inactive`, so an
  evening the operator works late costs one short run. A trigger binding with
  a `schedule` source and a filter on the away state declares the same thing
  in one place ([Trigger-Bindings.md](Trigger-Bindings.md#source-adapters)).
- **Origin.** A run's task records its origin as `scheduled_task`, which the
  away evidence counts under `worked`, so the operator sees that the schedule
  used the hours.
- **No privilege.** An away-hours schedule is an ordinary scheduled task with
  the manager's grants and an execution profile's budget; being away grants
  nothing more.
