// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scheduled Tasks configuration model (Phase S.1).
//!
//! See [`specs/Scheduled-Tasks.md`] §"Configuration model" for
//! the canonical definition.
//!
//! A Scheduled Task is a regular Agent Harbor task whose trigger is a
//! time-based schedule (cron, ISO 8601 interval, or RRULE subset)
//! rather than a direct operator invocation.  Each fire either creates
//! a new workspace task via the regular `/api/v1/tasks` pipeline or
//! delivers a synthetic inbound to a delegated agent on a configured
//! scope_key (the "wake up to scan hashtags" use case).
//!
//! This module is pure data: no protocol, no DB, no business logic.
//! S.1 ships the types + the SQL schema; S.2 ships REST CRUD on top of
//! them; S.3 ships the schedule parser; S.4 ships the runtime;
//! S.5..S.8 layer history persistence, lifecycle controls, the
//! manager-agent tool surface, and the operator UIs.
//!
//! # Serde shape
//!
//! Variant-carrying enums use the **internally-tagged** representation
//! with `#[serde(tag = "kind", rename_all = "snake_case")]` so payload
//! variants serialize as `{ "kind": "cron", "expression": "0 * * * *" }`
//! rather than the externally-tagged `{ "Cron": { "expression": "..." } }`
//! form.  Unit-only enums use the externally-tagged form so they
//! serialize as plain strings (`"Enabled"`, `"Allow"`, `"Pending"`).
//!
//! # ID types
//!
//! `ScheduledTaskId` and `ScheduledTaskRunId` are UUIDv7 strings (the
//! same convention as `DelegatedAgentId` in
//! [`super::delegated_agent`]).  `TenantId` is referenced as a plain
//! `String` alias because the host-side type lives in
//! `ah_local_db::tenant::TenantId` and we deliberately do not take a
//! build-time dep on that crate from `ah-domain-types`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::delegated_agent::DelegatedAgentId;

// ---------------------------------------------------------------------
// ID type aliases
// ---------------------------------------------------------------------

/// UUIDv7 string identifying a `ScheduledTask`.
pub type ScheduledTaskId = String;
/// UUIDv7 string identifying a `ScheduledTaskRun`.
pub type ScheduledTaskRunId = String;
/// UUID string identifying a tenant.  Validated upstream by
/// `ah_local_db::TenantId` when the value enters the DB layer; this
/// crate treats it as an opaque string.
pub type TenantId = String;

// ---------------------------------------------------------------------
// ScheduledTask
// ---------------------------------------------------------------------

/// One canonical configuration record backing the `scheduled_tasks`
/// table.  See the spec for the full design rationale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledTask {
    pub id: ScheduledTaskId,
    pub org_id: TenantId,
    pub name: String,
    pub description: Option<String>,
    pub status: ScheduledTaskStatus,
    /// When `status = Paused` this carries the optional auto-resume
    /// timestamp (the scheduler flips the row back to `Enabled` once
    /// `paused_until <= now`).  `None` means "paused indefinitely".
    pub paused_until: Option<DateTime<Utc>>,
    pub schedule: ScheduleSpec,
    pub target: ScheduledTaskSpec,
    pub concurrency_policy: ConcurrencyPolicy,
    pub misfire_policy: MisfirePolicy,
    pub history_retention: HistoryRetention,
    /// Scheduler bookkeeping: when the next fire is due.  Updated by
    /// the runtime after each fire.  `None` when the schedule is
    /// exhausted (e.g. RRULE with UNTIL in the past).
    pub next_fire_at: Option<DateTime<Utc>>,
    /// Scheduler bookkeeping: when the most recent fire was due.
    /// `None` when the task has never fired.
    pub last_fire_at: Option<DateTime<Utc>>,
    /// Scheduler bookkeeping: terminal state of the most recent run.
    /// `None` when the task has never fired.
    pub last_run_state: Option<RunState>,
    /// Number of consecutive failing terminal runs.  Reset to 0 on
    /// any successful run.
    pub consecutive_failure_count: u32,
    /// Per-task timeout used by the Phase S.8 Runner watcher: any run
    /// row whose `started_at + timeout_secs < now` is flipped to
    /// `Failed(failure_reason = "Timeout")` and the downstream
    /// dispatcher is asked to cancel.  `None` (the default) disables
    /// the watcher for this row.
    #[serde(default)]
    pub timeout_secs: Option<u32>,
    /// When `true` the Runner emits a `ScheduledTaskFailed`
    /// notification through the Notification Routing surface on
    /// terminal Failed transitions.  Defaults to `false` for
    /// backward-compat with pre-S.8 callers.
    #[serde(default)]
    pub notify_on_failure: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The workspace the task is instantiated for (its `ws_<ULID>`
    /// identity), filtered on by the list endpoint's `workspace_id`. Set on
    /// a practice-owned task from its instantiation scope; `None` for a task
    /// that names no workspace.
    #[serde(default)]
    pub workspace_uid: Option<String>,
    /// The catalog repository (`repos.id`) the task is instantiated for: set
    /// on a practice-owned task of repository scope.
    #[serde(default)]
    pub repository_id: Option<i64>,
    /// The Extension part that owns the task, or `None` for a manual task,
    /// which reconciliation never modifies or removes
    /// (`specs/Scheduled-Tasks.md` § "Planned Changes: Extension-Owned
    /// Schedules").
    #[serde(default)]
    pub owner: Option<ScheduledTaskOwner>,
    /// When reconciliation retired this owned task because its owner stopped
    /// being effective. A retired task never fires and keeps its run
    /// history; it is revived — same id — when the owner becomes effective
    /// again. Distinct from the `Disabled` soft-delete status.
    #[serde(default)]
    pub retired_at: Option<DateTime<Utc>>,
}

/// What happens to an in-flight run when its owned schedule is retired
/// (`on_retire` of the `[[schedules]]` part).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnRetire {
    /// The in-flight run is allowed to finish.
    #[default]
    Finish,
    /// The in-flight run is cancelled, with its task.
    Cancel,
}

/// The owner of a practice-owned scheduled task: its owner key and what the
/// surfaces show and enforce about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTaskOwner {
    /// The owner key `(extension, part kind, part id, instantiation scope)`;
    /// the tenant is the task's `org_id`.
    #[serde(flatten)]
    pub key: crate::practice_owner::PracticeOwnerKey,
    /// The owning Extension's display title, shown as "managed by practice
    /// <title>"; `None` when the manifest declares none (the name is shown).
    #[serde(default)]
    pub extension_title: Option<String>,
    /// The part's `on_retire`.
    #[serde(default)]
    pub on_retire: OnRetire,
    /// For each field the part sets from an option, the option's key: the
    /// field (`recurrence`, `target`, `concurrency_policy`) to the
    /// `${options.<key>}` it interpolates. A refused edit names it.
    #[serde(default)]
    pub controls: std::collections::BTreeMap<String, String>,
    /// The latest reconciliation failure of the part for this scope (an
    /// option value the part cannot materialize), naming the part and the
    /// option. The task keeps its last materialized form meanwhile.
    #[serde(default)]
    pub error: Option<String>,
}

impl ScheduledTaskOwner {
    /// The owning Extension as the surfaces name it: its title, else its
    /// name.
    pub fn display_name(&self) -> &str {
        self.extension_title.as_deref().unwrap_or(&self.key.extension)
    }

    /// Why an edit of `field` (`recurrence`, `target`, `concurrency_policy`,
    /// `owner`, `scope`, or `delete`) is refused: names the owning Extension
    /// and, when the field comes from an option, that option's configuration
    /// key.
    pub fn refusal(&self, field: &str) -> String {
        let extension = &self.key.extension;
        let managed = format!(
            "this scheduled task is managed by practice {} (Extension '{extension}', part \
             '{}')",
            self.display_name(),
            self.key.part_id
        );
        match self.controls.get(field) {
            Some(option) => format!(
                "{managed}: its {} comes from option '{option}'; change \
                 extensions.{extension}.options.{option} instead",
                field.replace('_', " ")
            ),
            None if field == "delete" => format!(
                "{managed}: it cannot be deleted; disable the Extension \
                 (extensions.{extension}.enabled = false) to retire it, or pause it"
            ),
            None => format!(
                "{managed}: its {} comes from the Extension's manifest; it changes only with \
                 the Extension or its configuration (extensions.{extension})",
                field.replace('_', " ")
            ),
        }
    }
}

/// Lifecycle status for a scheduled task.
///
/// * `Enabled`  -- the scheduler considers the row when polling
///   `due_now`.
/// * `Paused`   -- the scheduler skips the row; `paused_until` may
///   carry an auto-resume timestamp.
/// * `Disabled` -- soft-delete sentinel.  Hidden from default list
///   responses; preserved so the run history's FK target survives.
/// * `Completed` -- a one-shot (`ScheduleTrigger::At`) task whose instant has
///   been handled: it fired once (or its fire was skipped by policy) and
///   never fires again. Kept, with its run history, until deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduledTaskStatus {
    Enabled,
    Paused,
    Disabled,
    Completed,
}

impl ScheduledTaskStatus {
    /// Stable on-disk tag.  Matches the JSON serialization 1:1 so the
    /// `status` TEXT column doubles as the JSON tag.
    pub fn as_db_str(self) -> &'static str {
        match self {
            ScheduledTaskStatus::Enabled => "Enabled",
            ScheduledTaskStatus::Paused => "Paused",
            ScheduledTaskStatus::Disabled => "Disabled",
            ScheduledTaskStatus::Completed => "Completed",
        }
    }

    /// Parse the stable on-disk tag.
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "Enabled" => Some(Self::Enabled),
            "Paused" => Some(Self::Paused),
            "Disabled" => Some(Self::Disabled),
            "Completed" => Some(Self::Completed),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------
// ScheduleSpec / ScheduleTrigger
// ---------------------------------------------------------------------

/// The "when does this fire?" half of a scheduled task.  The
/// `trigger` is the schedule expression itself; `timezone` resolves
/// wall-clock fields; `jitter_secs` randomizes each fire to avoid
/// thundering herds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleSpec {
    pub trigger: ScheduleTrigger,
    /// IANA timezone (e.g. `"America/New_York"`); defaults to `"UTC"`.
    #[serde(default = "default_tz")]
    pub timezone: String,
    /// Random jitter applied per fire (uniform
    /// `[-jitter_secs/2, +jitter_secs/2]`).  `0` disables jitter.
    #[serde(default)]
    pub jitter_secs: u32,
    /// Optional natural-language description authored by the operator
    /// or the manager agent.  Stored verbatim for display and
    /// manager-agent round-tripping; the scheduler never consults it
    /// for next-fire computation.  See spec §"Schedule spec format".
    #[serde(default)]
    pub natural_language_hint: Option<String>,
}

fn default_tz() -> String {
    "UTC".to_string()
}

/// One of the three supported trigger forms.  See the spec's
/// §"Schedule spec format" for the accepted shapes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    /// 5-field POSIX cron expression (+ `@yearly`, `@daily`, ... aliases).
    Cron { expression: String },
    /// ISO 8601 duration (`"PT2H"`, `"PT30M"`, `"P1D"`).
    /// `anchor_at` pins the cadence to a specific moment; `None` =
    /// "from now".
    Interval {
        every_secs: u64,
        anchor_at: Option<DateTime<Utc>>,
    },
    /// Subset of RFC 5545 RRULE (FREQ + INTERVAL + BYDAY + BYHOUR +
    /// BYMINUTE + BYMONTH + BYMONTHDAY + UNTIL + COUNT).
    RRule { rule: String },
    /// One-shot: fires once at `at`, then the task is `Completed`
    /// (`specs/Scheduled-Tasks.md` § "The `at` trigger"). The wire form is an
    /// RFC 3339 timestamp with an explicit offset
    /// (<https://www.rfc-editor.org/rfc/rfc3339#section-5.6>), so the
    /// instant never depends on a time zone the creator did not state.
    At { at: DateTime<Utc> },
}

// ---------------------------------------------------------------------
// ConcurrencyPolicy / MisfirePolicy / HistoryRetention
// ---------------------------------------------------------------------

/// How concurrent fires of the same scheduled task interact.
///
/// * `Allow`   -- always dispatch; runs may overlap freely.
/// * `Forbid`  -- skip the fire if any previous run is still in
///   flight (recorded as `Skipped`).
/// * `Replace` -- cancel any in-flight run (recorded as `Cancelled`)
///   and dispatch the new fire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConcurrencyPolicy {
    Allow,
    Forbid,
    Replace,
}

impl ConcurrencyPolicy {
    /// Stable on-disk tag.  Matches the JSON serialization 1:1.
    pub fn as_db_str(self) -> &'static str {
        match self {
            ConcurrencyPolicy::Allow => "Allow",
            ConcurrencyPolicy::Forbid => "Forbid",
            ConcurrencyPolicy::Replace => "Replace",
        }
    }

    /// Parse the stable on-disk tag.
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "Allow" => Some(Self::Allow),
            "Forbid" => Some(Self::Forbid),
            "Replace" => Some(Self::Replace),
            _ => None,
        }
    }
}

/// What the scheduler does about fires that were missed while the
/// host was down.
///
/// * `RunOnce`                   -- fire once on startup (if any
///   fires were missed); resume normal cadence.
/// * `RunAll { catch_up_window_secs }`
///   -- catch up every missed fire whose due-time falls within the
///   window; older missed fires are recorded as `Skipped`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MisfirePolicy {
    RunOnce,
    RunAll { catch_up_window_secs: u64 },
}

/// How much run history to keep.  Both fields may be `None`, in
/// which case the host falls back to the global default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRetention {
    pub max_runs: Option<u32>,
    pub max_age_days: Option<u32>,
}

// ---------------------------------------------------------------------
// ScheduledTaskSpec (the "what fires" half)
// ---------------------------------------------------------------------

/// The "what does this fire?" half of a scheduled task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduledTaskSpec {
    /// Fire creates a new workspace task via `/api/v1/tasks`.  The
    /// payload is the wire shape that endpoint accepts; this crate
    /// stores it as opaque JSON.
    Task {
        task_payload_json: serde_json::Value,
    },
    /// Fire delivers a synthetic inbound to a delegated agent on a
    /// configured `scope_key` (subsumes "wake up to scan hashtags").
    DelegatedAgentInbound {
        agent_id: DelegatedAgentId,
        scope_key: String,
        inbound_payload_json: serde_json::Value,
    },
}

// ---------------------------------------------------------------------
// ScheduledTaskRun
// ---------------------------------------------------------------------

/// One row in `scheduled_task_runs` -- a single fire of a scheduled
/// task, from "claim" through terminal state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledTaskRun {
    pub id: ScheduledTaskRunId,
    pub scheduled_task_id: ScheduledTaskId,
    pub org_id: TenantId,
    /// When the fire was due.  The UNIQUE index on
    /// `(scheduled_task_id, fire_at)` deduplicates multi-host claims.
    pub fire_at: DateTime<Utc>,
    /// When the dispatcher actually started processing the fire.
    /// `None` while in `Pending`.
    pub started_at: Option<DateTime<Utc>>,
    /// When the fire reached its terminal state.  `None` for in-flight
    /// runs.
    pub ended_at: Option<DateTime<Utc>>,
    pub state: RunState,
    /// Set when the fire spawned a delegated-agent session (the
    /// `DelegatedAgentInbound` target).
    pub target_session_id: Option<String>,
    /// Set when the fire produced a workspace task (the `Task` target).
    pub target_task_id: Option<String>,
    /// Failure or skip reason; arbitrary string for human inspection.
    pub error: Option<String>,
    /// Structured cause for `Skipped` / `Replaced` rows.  Distinct
    /// from `error` so callers can categorise without parsing free
    /// text.  Known values:
    ///
    /// * `"ConcurrencyForbid"` -- the `Forbid` concurrency policy
    ///   refused to dispatch because a previous run was still in
    ///   flight (Phase S.5).
    /// * `"Misfire"`           -- a missed fire fell outside the
    ///   misfire catch-up window or, for `RunOnce`, was demoted by
    ///   the more recent missed fire (Phase S.5).
    /// * `"ConcurrencyReplace"` -- the `Replace` policy cancelled a
    ///   previously in-flight run to make room for a fresh dispatch
    ///   (recorded on the older run; Phase S.5).
    pub skipped_reason: Option<String>,
    /// Phase S.8 structured failure cause, distinct from `error` so
    /// operator UIs can categorise without parsing free text.
    /// Canonical values:
    ///
    /// * `"NoMatchingExecutor"` -- the executor matcher refused the
    ///   fire because no enrolled executor advertises the required
    ///   features (Executor-Enrollment §6.8 + spec verification
    ///   point 25).
    /// * `"Timeout"`            -- the Runner timeout watcher cancelled
    ///   a runaway run whose `started_at + task.timeout_secs < now`
    ///   (spec verification point 26).
    ///
    /// `None` when the run is not in a terminal failure state.
    #[serde(default)]
    pub failure_reason: Option<String>,
    /// Optional bag of dispatch-time and result metadata
    /// (override prompts, replaced-run ids, etc.).  Shape is open;
    /// the runtime layer writes it; this crate round-trips it.
    pub metadata_json: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------
// ScheduledTaskRunExtras (Phase S.6)
// ---------------------------------------------------------------------

/// Side-table row keyed `(run_id)` carrying the one-off dispatch
/// extras (override prompt, label overrides) supplied by the
/// `POST /api/v1/scheduled-tasks/{id}/trigger` endpoint.
///
/// The matching [`ScheduledTaskRun`] row stores a JSON pointer
/// `{"override_prompt_id": "<extras_id>"}` in its `metadata_json`
/// column so a reader can JOIN here to recover the extras.  Cleaned
/// up via `ON DELETE CASCADE` from the parent run row when the
/// history-retention reaper (S.5) deletes the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledTaskRunExtras {
    pub id: String,
    pub run_id: ScheduledTaskRunId,
    pub org_id: TenantId,
    /// One-off prompt that replaces `task_spec.task_payload_json.prompt`
    /// when the dispatcher forwards the trigger to the regular task
    /// surface.  The stored task spec is not mutated.
    pub override_prompt: Option<String>,
    /// Per-trigger label overrides; passed through to the dispatched
    /// task.  Empty when the trigger payload omitted `labels`.
    pub labels: Vec<String>,
    pub created_at: DateTime<Utc>,
}

/// Run-state machine.  See spec §"Run-state transitions".
///
/// State transitions (Phase S.5):
///
/// ```text
/// Pending -> Provisioning -> Running -> (Succeeded | Failed | Cancelled)
///                                       Skipped / Replaced are terminal
///                                       entry-states (never preceded
///                                       by Running).
/// ```
///
/// * `Pending`      -- claimed, not yet started.
/// * `Provisioning` -- dispatcher accepted the fire and is preparing
///   the downstream task (S.5; populated by the FireDispatcher).
/// * `Running`      -- dispatched: the dispatcher is processing the fire,
///   or (a `task` target) the task it created is still running; the run
///   takes that task's outcome when it ends.
/// * `Succeeded`    -- terminal success: the task completed, the inbound
///   was accepted, the system task ran.
/// * `Failed`       -- terminal failure: the dispatch or the task failed,
///   or the run exceeded `timeout_secs`.
/// * `Cancelled`    -- operator-initiated termination, or the task was
///   cancelled or stopped.
/// * `Skipped`      -- never dispatched (concurrency-forbid, misfire
///   window exceeded).
/// * `Replaced`     -- terminal entry-state: a more recent fire
///   superseded this run via `ConcurrencyPolicy::Replace` (S.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunState {
    Pending,
    Provisioning,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
    Replaced,
}

impl RunState {
    /// Stable on-disk tag.  Matches the JSON serialization 1:1.
    pub fn as_db_str(self) -> &'static str {
        match self {
            RunState::Pending => "Pending",
            RunState::Provisioning => "Provisioning",
            RunState::Running => "Running",
            RunState::Succeeded => "Succeeded",
            RunState::Failed => "Failed",
            RunState::Cancelled => "Cancelled",
            RunState::Skipped => "Skipped",
            RunState::Replaced => "Replaced",
        }
    }

    /// Parse the stable on-disk tag.
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "Pending" => Some(Self::Pending),
            "Provisioning" => Some(Self::Provisioning),
            "Running" => Some(Self::Running),
            "Succeeded" => Some(Self::Succeeded),
            "Failed" => Some(Self::Failed),
            "Cancelled" => Some(Self::Cancelled),
            "Skipped" => Some(Self::Skipped),
            "Replaced" => Some(Self::Replaced),
            _ => None,
        }
    }

    /// True for terminal states (`Succeeded`, `Failed`, `Cancelled`,
    /// `Skipped`, `Replaced`).  Once a run reaches a terminal state
    /// it never leaves it.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RunState::Succeeded
                | RunState::Failed
                | RunState::Cancelled
                | RunState::Skipped
                | RunState::Replaced
        )
    }

    /// True when the run is still in-flight (`Pending`, `Provisioning`,
    /// `Running`).  Used by `ConcurrencyPolicy::Forbid` / `Replace`
    /// enforcement (S.5) and by the history reaper to skip rows that
    /// are not yet terminal.
    pub fn is_in_flight(self) -> bool {
        matches!(
            self,
            RunState::Pending | RunState::Provisioning | RunState::Running
        )
    }
}

// ---------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn scheduled_task_serde_round_trip_all_kinds() {
        // ScheduleTrigger: Cron.
        let trigger = ScheduleTrigger::Cron {
            expression: "0 9 * * 1-5".into(),
        };
        let json_str = serde_json::to_string(&trigger).expect("serialize cron");
        let parsed: ScheduleTrigger = serde_json::from_str(&json_str).expect("deserialize cron");
        assert_eq!(parsed, trigger);
        // Sanity: wire shape carries the "kind" tag.
        assert!(json_str.contains("\"kind\":\"cron\""));
        assert!(json_str.contains("\"expression\":\"0 9 * * 1-5\""));

        // ScheduleTrigger: Interval without anchor.
        let trigger = ScheduleTrigger::Interval {
            every_secs: 7200,
            anchor_at: None,
        };
        let json_str = serde_json::to_string(&trigger).unwrap();
        let parsed: ScheduleTrigger = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, trigger);

        // ScheduleTrigger: Interval with anchor.
        let anchor = DateTime::parse_from_rfc3339("2026-06-11T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let trigger = ScheduleTrigger::Interval {
            every_secs: 1800,
            anchor_at: Some(anchor),
        };
        let json_str = serde_json::to_string(&trigger).unwrap();
        let parsed: ScheduleTrigger = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, trigger);

        // ScheduleTrigger: At takes an RFC 3339 instant with an offset and
        // stores it as the UTC instant it names; one with no offset is refused.
        let trigger: ScheduleTrigger =
            serde_json::from_str(r#"{"kind":"at","at":"2026-12-01T09:00:00+01:00"}"#)
                .expect("deserialize at with an offset");
        assert_eq!(
            trigger,
            ScheduleTrigger::At {
                at: DateTime::parse_from_rfc3339("2026-12-01T08:00:00Z")
                    .unwrap()
                    .with_timezone(&Utc),
            }
        );
        let json_str = serde_json::to_string(&trigger).unwrap();
        assert!(json_str.contains(r#""kind":"at""#), "{json_str}");
        assert_eq!(
            serde_json::from_str::<ScheduleTrigger>(&json_str).unwrap(),
            trigger
        );
        assert!(
            serde_json::from_str::<ScheduleTrigger>(r#"{"kind":"at","at":"2026-12-01T09:00:00"}"#)
                .is_err(),
            "an instant with no offset must be refused"
        );

        // ScheduleTrigger: RRule.
        let trigger = ScheduleTrigger::RRule {
            rule: "FREQ=WEEKLY;BYDAY=MO,WE,FR".into(),
        };
        let json_str = serde_json::to_string(&trigger).unwrap();
        let parsed: ScheduleTrigger = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, trigger);

        // ConcurrencyPolicy: every variant.
        for policy in [
            ConcurrencyPolicy::Allow,
            ConcurrencyPolicy::Forbid,
            ConcurrencyPolicy::Replace,
        ] {
            let json_str = serde_json::to_string(&policy).unwrap();
            let parsed: ConcurrencyPolicy = serde_json::from_str(&json_str).unwrap();
            assert_eq!(parsed, policy);
        }

        // MisfirePolicy: RunOnce.
        let policy = MisfirePolicy::RunOnce;
        let json_str = serde_json::to_string(&policy).unwrap();
        let parsed: MisfirePolicy = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, policy);
        assert!(json_str.contains("\"kind\":\"run_once\""));

        // MisfirePolicy: RunAll.
        let policy = MisfirePolicy::RunAll {
            catch_up_window_secs: 7200,
        };
        let json_str = serde_json::to_string(&policy).unwrap();
        let parsed: MisfirePolicy = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, policy);

        // RunState: every variant.
        for state in [
            RunState::Pending,
            RunState::Provisioning,
            RunState::Running,
            RunState::Succeeded,
            RunState::Failed,
            RunState::Cancelled,
            RunState::Skipped,
            RunState::Replaced,
        ] {
            let json_str = serde_json::to_string(&state).unwrap();
            let parsed: RunState = serde_json::from_str(&json_str).unwrap();
            assert_eq!(parsed, state);
        }

        // ScheduledTaskStatus: every variant.
        for status in [
            ScheduledTaskStatus::Enabled,
            ScheduledTaskStatus::Paused,
            ScheduledTaskStatus::Disabled,
            ScheduledTaskStatus::Completed,
        ] {
            let json_str = serde_json::to_string(&status).unwrap();
            let parsed: ScheduledTaskStatus = serde_json::from_str(&json_str).unwrap();
            assert_eq!(parsed, status);
        }

        // ScheduledTaskSpec: Task.
        let spec = ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "hello", "workspace_id": "ws-1" }),
        };
        let json_str = serde_json::to_string(&spec).unwrap();
        let parsed: ScheduledTaskSpec = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, spec);

        // ScheduledTaskSpec: DelegatedAgentInbound.
        let spec = ScheduledTaskSpec::DelegatedAgentInbound {
            agent_id: "agent-1".into(),
            scope_key: "hashtag:#devops".into(),
            inbound_payload_json: json!({ "text": "scan now" }),
        };
        let json_str = serde_json::to_string(&spec).unwrap();
        let parsed: ScheduledTaskSpec = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, spec);
    }

    #[test]
    fn schedule_spec_defaults_for_optional_fields() {
        // timezone defaults to "UTC" when absent; jitter_secs defaults
        // to 0.
        let spec: ScheduleSpec =
            serde_json::from_str(r#"{ "trigger": { "kind": "cron", "expression": "0 * * * *" } }"#)
                .expect("parse minimal");
        assert_eq!(spec.timezone, "UTC");
        assert_eq!(spec.jitter_secs, 0);

        // Round-trip with explicit values.
        let spec = ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 9 * * 1-5".into(),
            },
            timezone: "Europe/Berlin".into(),
            jitter_secs: 300,
            natural_language_hint: Some("every weekday at 9am Berlin".into()),
        };
        let json_str = serde_json::to_string(&spec).unwrap();
        let parsed: ScheduleSpec = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed, spec);
    }

    #[test]
    fn run_state_is_terminal_classification() {
        assert!(!RunState::Pending.is_terminal());
        assert!(!RunState::Provisioning.is_terminal());
        assert!(!RunState::Running.is_terminal());
        assert!(RunState::Succeeded.is_terminal());
        assert!(RunState::Failed.is_terminal());
        assert!(RunState::Cancelled.is_terminal());
        assert!(RunState::Skipped.is_terminal());
        assert!(RunState::Replaced.is_terminal());

        assert!(RunState::Pending.is_in_flight());
        assert!(RunState::Provisioning.is_in_flight());
        assert!(RunState::Running.is_in_flight());
        assert!(!RunState::Succeeded.is_in_flight());
        assert!(!RunState::Failed.is_in_flight());
        assert!(!RunState::Cancelled.is_in_flight());
        assert!(!RunState::Skipped.is_in_flight());
        assert!(!RunState::Replaced.is_in_flight());
    }

    #[test]
    fn db_str_round_trip_all_enum_tags() {
        for s in [
            ScheduledTaskStatus::Enabled,
            ScheduledTaskStatus::Paused,
            ScheduledTaskStatus::Disabled,
            ScheduledTaskStatus::Completed,
        ] {
            assert_eq!(ScheduledTaskStatus::from_db_str(s.as_db_str()), Some(s));
        }
        for p in [
            ConcurrencyPolicy::Allow,
            ConcurrencyPolicy::Forbid,
            ConcurrencyPolicy::Replace,
        ] {
            assert_eq!(ConcurrencyPolicy::from_db_str(p.as_db_str()), Some(p));
        }
        for s in [
            RunState::Pending,
            RunState::Provisioning,
            RunState::Running,
            RunState::Succeeded,
            RunState::Failed,
            RunState::Cancelled,
            RunState::Skipped,
            RunState::Replaced,
        ] {
            assert_eq!(RunState::from_db_str(s.as_db_str()), Some(s));
        }
        assert!(ScheduledTaskStatus::from_db_str("nope").is_none());
        assert!(ConcurrencyPolicy::from_db_str("").is_none());
        assert!(RunState::from_db_str("invalid").is_none());
    }
}
