// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager-agent tool surface for the Scheduled Tasks subsystem
//! (Phase S.7 of `specs/Scheduled-Tasks.md`).
//!
//! Each method on [`ScheduledTaskTools`] is a thin wrapper over the
//! S.1 [`ScheduledTasksStore`] + S.3 parser + the S.6 lifecycle handlers,
//! suitable for invocation from the manager-agent tool runtime.
//!
//! # Why a separate crate?
//!
//! The "manager-agent tool runtime" -- the component that exposes a
//! callable surface to the manager-agent LLM -- does not exist as a
//! single crate at the time S.7 lands.  The REST surface
//! ([`crates/ah-rest-server/src/handlers/scheduled_tasks.rs`]) is the
//! canonical execution path; this crate provides a Rust-native API
//! that:
//!
//! * Skips the HTTP layer entirely (the manager runs in-process with
//!   the database).
//! * Is reusable from a future manager-agent tool registry once that
//!   ships (see the milestone S.7 `Deferred work` block).
//! * Bundles "show" responses (config + next_fires + recent_runs) so
//!   the manager agent presents a complete summary without
//!   orchestrating multiple round-trips.
//!
//! The methods deliberately mirror the REST surface's request /
//! response shapes (using the same DTO types where it makes sense) so
//! a future "thin shim" can map each tool call to the matching REST
//! handler with zero translation cost.
//!
//! # Tool namespace
//!
//! The manager-agent namespace per spec §"Manager-Agent tool surface" is:
//!
//! | Tool                                  | Method                  |
//! |---------------------------------------|-------------------------|
//! | `manager.scheduled_task.create`       | [`ScheduledTaskTools::create`]       |
//! | `manager.scheduled_task.list`         | [`ScheduledTaskTools::list`]         |
//! | `manager.scheduled_task.show`         | [`ScheduledTaskTools::show`]         |
//! | `manager.scheduled_task.update`       | [`ScheduledTaskTools::update`]       |
//! | `manager.scheduled_task.pause`        | [`ScheduledTaskTools::pause`]        |
//! | `manager.scheduled_task.resume`       | [`ScheduledTaskTools::resume`]       |
//! | `manager.scheduled_task.trigger`      | [`ScheduledTaskTools::trigger`]      |
//! | `manager.scheduled_task.delete`       | [`ScheduledTaskTools::delete`]       |
//! | `manager.scheduled_task.show_runs`    | [`ScheduledTaskTools::show_runs`]    |
//! | `manager.scheduled_task.cancel_run`   | [`ScheduledTaskTools::cancel_run`]   |
//! | `manager.scheduled_task.parse_natural`| [`ScheduledTaskTools::parse_natural`]|

pub mod manager_shim;

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduledTask,
    ScheduledTaskRun, ScheduledTaskRunExtras, ScheduledTaskSpec, ScheduledTaskStatus, TenantId,
};
use ah_local_db::{ScheduledTasksDbError, ScheduledTasksStore};
use ah_scheduled_tasks_parser::{
    ParseError, ScheduleError, parse_natural as parse_natural_inner, preview_fires,
    preview_fires_for_task, scheduled_next_fire_at,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::AnyPool;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use uuid::Uuid;

// ---------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------

/// Errors returned by every [`ScheduledTaskTools`] method.
///
/// The variants are intentionally coarse so the manager-agent runtime
/// can map them onto its own typed result without parsing free-text
/// detail strings.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The requested entity (task or run) does not exist within the
    /// configured tenant, or belongs to a different tenant (the
    /// surface does not distinguish those two cases).
    #[error("not found")]
    NotFound,

    /// The caller supplied a payload the tool refuses (e.g. empty
    /// name, conflicting trigger fields).
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// The schedule expression or natural-language form failed to
    /// parse / compute fires.
    #[error("schedule error: {0}")]
    Schedule(#[from] ScheduleError),

    /// The natural-language parser rejected the input.  Distinct from
    /// [`ToolError::Schedule`] so the manager agent can branch on
    /// "did the operator's English fail to parse?" vs "is the stored
    /// expression invalid?".
    #[error("natural-language parse error: {0}")]
    NaturalLanguage(#[from] ParseError),

    /// Wraps any underlying [`ScheduledTasksDbError`].
    #[error("storage error: {0}")]
    Storage(String),

    /// The call needs a capability the server did not give this tool
    /// surface, and nothing was changed: a `Replace` trigger that would
    /// have to stop a replaced run's downstream task, on a surface built
    /// without [`ServerHooks`].
    #[error("unsupported: {0}")]
    Unsupported(String),
}

impl From<ScheduledTasksDbError> for ToolError {
    fn from(e: ScheduledTasksDbError) -> Self {
        ToolError::Storage(e.to_string())
    }
}

// ---------------------------------------------------------------------
// Server hooks
// ---------------------------------------------------------------------

/// Why a [`ServerHooks`] call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{detail}")]
pub struct ServerHookError {
    /// What went wrong, for the log.
    pub detail: String,
}

impl ServerHookError {
    /// Wrap any displayable cause.
    pub fn new(detail: impl std::fmt::Display) -> Self {
        Self {
            detail: detail.to_string(),
        }
    }
}

/// What the tools need from the server that registers them to act on a
/// scheduled task's in-flight runs, as the REST trigger and the Runner do.
///
/// A `task` fire's run stays in flight while its downstream task runs.
/// Under [`ConcurrencyPolicy::Replace`], [`ScheduledTaskTools::trigger`]
/// replaces every in-flight run, and the REST trigger and the Runner's own
/// `Replace` show the two things that takes:
///
/// * The fire-time check of a practice-owned task, made before the policy
///   acts ([`Self::owner_is_effective`]). A task whose owner is no longer
///   effective is skipped, and its in-flight run, which its `on_retire` may
///   let finish, is neither replaced nor cancelled.
/// * The cancel of each replaced run's task ([`Self::cancel_task`]), which
///   `specs/Scheduled-Tasks.md` § "Concurrency policy" sends "through the
///   normal task-cancel endpoint". Once a run is `Replaced` nothing else
///   stops its task: the Runner follows only `Running` runs, and its
///   timeout watcher only in-flight ones.
///
/// The tools hold only a pool and a tenant, so the server supplies these
/// ([`ScheduledTaskTools::with_server_hooks`],
/// [`manager_shim::register_all_with_server_hooks`]). A server implements
/// them as its fire dispatcher does for the Runner's own fires.
#[async_trait::async_trait]
pub trait ServerHooks: Send + Sync {
    /// The fire-time check of a practice-owned task
    /// (`specs/Scheduled-Tasks.md` § "Planned Changes: Extension-Owned
    /// Schedules", item 4): whether `task`'s owner, its Extension in its
    /// instantiation scope, is still effective. Asked only for a task that
    /// has an owner and is not retired.
    async fn owner_is_effective(&self, task: &ScheduledTask) -> Result<bool, ServerHookError>;

    /// Cancel the workspace task `task_id` of organization `org_id`, in
    /// process, through the body of the task-cancel route
    /// (`DELETE /api/v1/tasks/{id}`). Answer `Ok(())` for a task that no
    /// longer exists: it may have ended between the tools' read of the run
    /// and the cancel.
    async fn cancel_task(&self, org_id: &str, task_id: &str) -> Result<(), ServerHookError>;
}

// ---------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------

/// Body for [`ScheduledTaskTools::create`].
///
/// Mirrors the REST `CreateScheduledTaskRequest` so the future
/// registry shim can forward the same shape; the timestamps,
/// scheduler bookkeeping fields, and `id` are filled in here.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateInput {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub schedule: ScheduleSpec,
    pub target: ScheduledTaskSpec,
    #[serde(default = "default_concurrency_policy")]
    pub concurrency_policy: ConcurrencyPolicy,
    #[serde(default = "default_misfire_policy")]
    pub misfire_policy: MisfirePolicy,
    #[serde(default)]
    pub history_retention: HistoryRetention,
    #[serde(default = "default_status")]
    pub status: ScheduledTaskStatus,
    #[serde(default)]
    pub paused_until: Option<DateTime<Utc>>,
}

fn default_concurrency_policy() -> ConcurrencyPolicy {
    ConcurrencyPolicy::Allow
}
fn default_misfire_policy() -> MisfirePolicy {
    MisfirePolicy::RunOnce
}
fn default_status() -> ScheduledTaskStatus {
    ScheduledTaskStatus::Enabled
}

/// Filters for [`ScheduledTaskTools::list`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListInput {
    /// When `true`, include soft-deleted (`Disabled`) rows.
    #[serde(default)]
    pub include_disabled: bool,
    /// Tristate filter on the `Paused` status: `Some(true)` → only
    /// paused rows, `Some(false)` → exclude paused rows, `None` → no
    /// filter.
    #[serde(default)]
    pub paused: Option<bool>,
}

/// Partial-update body for [`ScheduledTaskTools::update`].
///
/// Every field is optional; absent fields leave the stored row's value
/// alone.  Mirrors the REST `PatchScheduledTaskRequest` shape, minus
/// the explicit `Option<Option<T>>` tristate (the tool surface treats
/// `None` as "leave alone" exclusively; clearing a value requires the
/// dedicated `clear_*` knob — see `clear_description` / `clear_paused_until`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Sets `description = None` when `true`.  Overrides any
    /// `description` field above.
    #[serde(default)]
    pub clear_description: bool,
    #[serde(default)]
    pub status: Option<ScheduledTaskStatus>,
    #[serde(default)]
    pub paused_until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub clear_paused_until: bool,
    #[serde(default)]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub target: Option<ScheduledTaskSpec>,
    #[serde(default)]
    pub concurrency_policy: Option<ConcurrencyPolicy>,
    #[serde(default)]
    pub misfire_policy: Option<MisfirePolicy>,
    #[serde(default)]
    pub history_retention: Option<HistoryRetention>,
}

/// Body for [`ScheduledTaskTools::trigger`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TriggerInput {
    /// Override prompt forwarded to the dispatched task via the
    /// `ScheduledTaskRunExtras` side-table.
    #[serde(default)]
    pub override_prompt: Option<String>,
    /// Per-trigger label overrides forwarded to the dispatched task.
    #[serde(default)]
    pub labels: Vec<String>,
}

// ---------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------

/// Response for [`ScheduledTaskTools::show`].  Bundles the
/// configuration row + the next 5 wall-clock fires + the last 10 run
/// rows so the manager agent presents a complete summary without
/// orchestrating multiple round-trips (per spec §"Deliverables").
#[derive(Debug, Clone, Serialize)]
pub struct ShowOutput {
    pub task: ScheduledTask,
    pub next_fires: Vec<DateTime<Utc>>,
    pub recent_runs: Vec<ScheduledTaskRun>,
}

/// Response for [`ScheduledTaskTools::trigger`].  Mirrors the REST
/// trigger response shape: the newly-created `Pending` run row + the
/// list of replaced run ids under the `Replace` concurrency policy.
#[derive(Debug, Clone, Serialize)]
pub struct TriggerOutput {
    pub run: ScheduledTaskRun,
    /// Set only when the configured concurrency policy is `Replace`
    /// AND at least one in-flight run was flipped to `Replaced`. For each
    /// one that had a downstream task, a cancel of that task was asked of
    /// the [`ServerHooks`]; a cancel that fails is logged, not reported
    /// here, and the run stays `Replaced`.
    pub replaced_run_ids: Vec<String>,
    /// `true` when the run was recorded as `Skipped` instead of
    /// `Pending` (its `skipped_reason` says why): under `Forbid` because
    /// an in-flight run already existed, or under `Replace` because the
    /// task is practice-owned and its owner is not effective.
    pub skipped: bool,
}

/// Response for [`ScheduledTaskTools::parse_natural`].
///
/// `human_echo` reformats the parsed spec into a single English
/// sentence so the manager agent can display the parsed shape back to
/// the operator for confirmation before persisting.
#[derive(Debug, Clone, Serialize)]
pub struct ParsedScheduleOutput {
    pub spec: ScheduleSpec,
    pub human_echo: String,
    pub next_fires: Vec<DateTime<Utc>>,
}

// ---------------------------------------------------------------------
// ScheduledTaskTools
// ---------------------------------------------------------------------

const SHOW_NEXT_FIRES: u32 = 5;
const SHOW_RECENT_RUNS: u32 = 10;

/// Manager-agent tool surface, parameterised over a database pool +
/// tenant identifier.
///
/// `wakeup_tx` is the same unbounded channel the REST surface uses to
/// nudge the [`Runner`][1] after a write -- callers in test contexts
/// without a live runner can omit it; the writes still persist and the
/// runner (if any) eventually polls them at the natural cadence.
///
/// [1]: ah_scheduled_tasks_runtime::Runner
pub struct ScheduledTaskTools<'a> {
    store: ScheduledTasksStore<'a>,
    org_id: TenantId,
    wakeup_tx: Option<UnboundedSender<()>>,
    /// The server's owner check and task cancel; see [`ServerHooks`].
    server_hooks: Option<Arc<dyn ServerHooks>>,
}

impl<'a> ScheduledTaskTools<'a> {
    /// Build a new tools surface around the supplied pool + tenant.
    pub fn new(pool: &'a AnyPool, org_id: TenantId) -> Self {
        Self {
            store: ScheduledTasksStore::new(pool),
            org_id,
            wakeup_tx: None,
            server_hooks: None,
        }
    }

    /// Attach the server's [`ServerHooks`]. Under
    /// [`ConcurrencyPolicy::Replace`], [`Self::trigger`] asks them whether a
    /// practice-owned task's owner is effective before it replaces anything,
    /// and has them cancel the downstream task of every run it replaces.
    /// Without them, such a trigger is refused ([`ToolError::Unsupported`])
    /// when a run it would replace has a downstream task, and only a retired
    /// owner is noticed.
    pub fn with_server_hooks(mut self, hooks: Arc<dyn ServerHooks>) -> Self {
        self.server_hooks = Some(hooks);
        self
    }

    /// Attach a [`Runner`] wake-up channel so writes that should
    /// trigger an immediate re-poll do so.
    ///
    /// [`Runner`]: ah_scheduled_tasks_runtime::Runner
    pub fn with_wakeup(mut self, tx: UnboundedSender<()>) -> Self {
        self.wakeup_tx = Some(tx);
        self
    }

    fn wake_runner(&self) {
        if let Some(tx) = self.wakeup_tx.as_ref() {
            let _ = tx.send(());
        }
    }

    /// The fire-time check of a practice-owned task, which a `Replace`
    /// trigger makes before it replaces anything, as the REST trigger does:
    /// why the trigger must be skipped, or `None` when it may proceed
    /// (always for a manual task). A retired task is skipped
    /// (`OwnerNotEffective`) without asking. Otherwise the server is asked
    /// ([`ServerHooks::owner_is_effective`]), and a check that cannot be
    /// made skips the trigger too (`OwnerCheckFailed`): a trigger of a task
    /// whose practice may be off must not cancel the in-flight run its
    /// `on_retire` may let finish. Without server hooks only the retirement
    /// is checked; the Runner checks the owner of the new run again when it
    /// dispatches it.
    async fn owner_skip_reason(&self, task: &ScheduledTask) -> Option<&'static str> {
        task.owner.as_ref()?;
        if task.retired_at.is_some() {
            return Some("OwnerNotEffective");
        }
        let hooks = self.server_hooks.as_ref()?;
        match hooks.owner_is_effective(task).await {
            Ok(true) => None,
            Ok(false) => Some("OwnerNotEffective"),
            Err(error) => {
                tracing::warn!(
                    org_id = %self.org_id,
                    task_id = %task.id,
                    %error,
                    "the owner fire-time check of a trigger failed; skipping it"
                );
                Some("OwnerCheckFailed")
            }
        }
    }

    /// Record a trigger of `task` that is not fired as a `Skipped` run
    /// carrying `reason`, and answer it with that run and `skipped = true`.
    async fn record_skipped_trigger(
        &self,
        task: &ScheduledTask,
        now: DateTime<Utc>,
        reason: &str,
    ) -> Result<TriggerOutput, ToolError> {
        let skipped = ScheduledTaskRun {
            id: Uuid::now_v7().to_string(),
            scheduled_task_id: task.id.clone(),
            org_id: self.org_id.clone(),
            fire_at: now,
            started_at: None,
            ended_at: Some(now),
            state: RunState::Skipped,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: Some(reason.to_string()),
            failure_reason: None,
            metadata_json: Some(serde_json::json!({ "trigger_origin": "manager_tool" })),
            created_at: now,
        };
        self.store.create_run(&skipped).await?;
        Ok(TriggerOutput {
            run: skipped,
            replaced_run_ids: Vec::new(),
            skipped: true,
        })
    }

    /// Refuse a `Replace` trigger whose `in_flight` runs (as
    /// [`ScheduledTasksStore::list_in_flight_run_ids`] lists them) include
    /// one with a downstream task, when this surface has no
    /// [`ServerHooks`]. Replacing that run would leave its task running
    /// with nothing to stop it, so the trigger fails before it changes
    /// anything. A `Pending` run has no task yet and needs no cancel.
    fn refuse_uncancellable_replace(
        &self,
        in_flight: &[(String, Option<String>)],
    ) -> Result<(), ToolError> {
        if self.server_hooks.is_some() {
            return Ok(());
        }
        let with_task = in_flight
            .iter()
            .find_map(|(run_id, task_id)| task_id.as_deref().map(|task_id| (run_id, task_id)));
        match with_task {
            Some((run_id, task_id)) => Err(ToolError::Unsupported(format!(
                "the trigger would replace run {run_id}, whose downstream task {task_id} may \
                 still be running, and this tool surface has no server hooks to stop it; \
                 nothing was changed"
            ))),
            None => Ok(()),
        }
    }

    /// Cancel the downstream task `task_id` of the run `run_id`, which a
    /// `Replace` trigger has just flipped to `Replaced`, through the
    /// [`ServerHooks`]. Best effort, as in the REST trigger and the
    /// Runner's own `Replace`: a failure is logged, and the run's `Replaced`
    /// state stands as the authoritative record.
    async fn cancel_replaced_task(&self, run_id: &str, task_id: &str) {
        let Some(hooks) = self.server_hooks.as_ref() else {
            // `trigger` refuses a replacement it cannot cancel before it
            // flips any run, so this is not reached; were it, say so.
            tracing::warn!(
                org_id = %self.org_id,
                run_id,
                task_id,
                "no server hooks: the replaced run's downstream task was left running"
            );
            return;
        };
        match hooks.cancel_task(&self.org_id, task_id).await {
            Ok(()) => tracing::info!(
                org_id = %self.org_id,
                run_id,
                task_id,
                "the replaced run's downstream task was cancelled"
            ),
            Err(error) => tracing::warn!(
                org_id = %self.org_id,
                run_id,
                task_id,
                %error,
                "the replaced run's downstream task could not be cancelled"
            ),
        }
    }

    // -----------------------------------------------------------------
    // Tool methods
    // -----------------------------------------------------------------

    /// `manager.scheduled_task.create` -- persist a new scheduled
    /// task.  Returns the freshly-allocated row.
    pub async fn create(&self, payload: CreateInput) -> Result<ScheduledTask, ToolError> {
        if payload.name.trim().is_empty() {
            return Err(ToolError::InvalidInput("name must be non-empty".into()));
        }
        let now = Utc::now();
        let mut task = ScheduledTask {
            id: Uuid::now_v7().to_string(),
            org_id: self.org_id.clone(),
            name: payload.name,
            description: payload.description,
            status: payload.status,
            paused_until: payload.paused_until,
            schedule: payload.schedule,
            target: payload.target,
            concurrency_policy: payload.concurrency_policy,
            misfire_policy: payload.misfire_policy,
            history_retention: payload.history_retention,
            next_fire_at: None,
            last_fire_at: None,
            last_run_state: None,
            consecutive_failure_count: 0,
            timeout_secs: None,
            notify_on_failure: false,
            created_at: now,
            updated_at: now,
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        };
        // A one-shot in the past, beyond the horizon or with jitter would
        // never fire: refuse it instead of storing a task that sits idle.
        ah_scheduled_tasks_parser::check_one_shot(&task.schedule, now)?;
        // Best-effort compute next_fire_at (through the helper the REST
        // surface and the Runner share, so it is anchored and jittered the
        // same way) so the Runner picks it up on its next poll. A schedule
        // that fails to compute a next fire at creation time is allowed;
        // the row is persisted with `next_fire_at = None` and the operator
        // can patch later.
        task.next_fire_at = scheduled_next_fire_at(&task, now).ok().flatten();
        self.store.create_task(&task).await?;
        self.wake_runner();
        Ok(task)
    }

    /// `manager.scheduled_task.list` -- list all scheduled tasks in
    /// the configured tenant.
    pub async fn list(&self, params: ListInput) -> Result<Vec<ScheduledTask>, ToolError> {
        let mut items = self.store.list_tasks(&self.org_id, params.include_disabled).await?;
        if let Some(want_paused) = params.paused {
            items.retain(|t| matches!(t.status, ScheduledTaskStatus::Paused) == want_paused);
        }
        Ok(items)
    }

    /// `manager.scheduled_task.show` -- task + next 5 fires + last 10 runs.
    pub async fn show(&self, id: &str) -> Result<ShowOutput, ToolError> {
        let task = self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        let next_fires = preview_fires_for_task(&task, Utc::now(), SHOW_NEXT_FIRES)?;
        let recent_runs = self.store.list_runs(&self.org_id, id, SHOW_RECENT_RUNS).await?;
        Ok(ShowOutput {
            task,
            next_fires,
            recent_runs,
        })
    }

    /// `manager.scheduled_task.update` -- partial update.  The
    /// scheduler bookkeeping fields (`next_fire_at`, `last_*`) are
    /// recomputed when the schedule field changes.
    pub async fn update(&self, id: &str, payload: UpdateInput) -> Result<ScheduledTask, ToolError> {
        let mut current =
            self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        if current.status == ScheduledTaskStatus::Completed
            || payload.status == Some(ScheduledTaskStatus::Completed)
        {
            return Err(ToolError::InvalidInput(
                "a completed one-shot cannot be changed, and a task is only completed by its \
                 own fire: create a new one"
                    .into(),
            ));
        }
        if let Some(name) = payload.name {
            if name.trim().is_empty() {
                return Err(ToolError::InvalidInput("name must be non-empty".into()));
            }
            current.name = name;
        }
        if payload.clear_description {
            current.description = None;
        } else if let Some(d) = payload.description {
            current.description = Some(d);
        }
        let hold_changed = payload.status.is_some_and(|status| status != current.status)
            || payload.clear_paused_until
            || payload.paused_until.is_some();
        if let Some(status) = payload.status {
            current.status = status;
        }
        if payload.clear_paused_until {
            current.paused_until = None;
        } else if let Some(p) = payload.paused_until {
            current.paused_until = Some(p);
        }
        let schedule_changed = payload.schedule.is_some();
        if let Some(s) = payload.schedule {
            current.schedule = s;
        }
        if let Some(t) = payload.target {
            current.target = t;
        }
        if let Some(p) = payload.concurrency_policy {
            current.concurrency_policy = p;
        }
        if let Some(p) = payload.misfire_policy {
            current.misfire_policy = p;
        }
        if let Some(r) = payload.history_retention {
            current.history_retention = r;
        }
        let now = Utc::now();
        if schedule_changed {
            ah_scheduled_tasks_parser::check_one_shot(&current.schedule, now)?;
        }
        if schedule_changed || hold_changed {
            current.next_fire_at = scheduled_next_fire_at(&current, now).ok().flatten();
        }
        current.updated_at = now;
        self.store.update_task(&current).await?;
        if schedule_changed || hold_changed {
            self.wake_runner();
        }
        Ok(current)
    }

    /// `manager.scheduled_task.pause` -- flip to `Paused`; idempotent.
    pub async fn pause(&self, id: &str) -> Result<ScheduledTask, ToolError> {
        let mut task = self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        refuse_completed(&task)?;
        if matches!(task.status, ScheduledTaskStatus::Paused) {
            self.wake_runner();
            return Ok(task);
        }
        task.status = ScheduledTaskStatus::Paused;
        task.next_fire_at = None;
        task.updated_at = Utc::now();
        self.store.update_task(&task).await?;
        self.wake_runner();
        Ok(task)
    }

    /// `manager.scheduled_task.resume` -- flip back to `Enabled` and
    /// recompute `next_fire_at`.  Idempotent on an already-enabled row.
    pub async fn resume(&self, id: &str) -> Result<ScheduledTask, ToolError> {
        let mut task = self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        refuse_completed(&task)?;
        if matches!(task.status, ScheduledTaskStatus::Enabled) {
            self.wake_runner();
            return Ok(task);
        }
        task.status = ScheduledTaskStatus::Enabled;
        task.paused_until = None;
        let now = Utc::now();
        task.next_fire_at = scheduled_next_fire_at(&task, now).ok().flatten();
        task.updated_at = now;
        self.store.update_task(&task).await?;
        self.wake_runner();
        Ok(task)
    }

    /// `manager.scheduled_task.trigger` -- fire the task immediately
    /// by inserting a `Pending` run row at `fire_at = now`.
    ///
    /// Honors the configured [`ConcurrencyPolicy`]:
    ///
    /// * `Allow`   → always insert a `Pending` row.
    /// * `Forbid`  → when an in-flight run exists, insert a `Skipped`
    ///   row with `skipped_reason = "ConcurrencyForbid"` and return it
    ///   with `skipped = true`.
    /// * `Replace` → first, for a practice-owned task, the fire-time owner
    ///   check, as in the REST trigger: a task that is retired, or whose
    ///   owner the [`ServerHooks`] report not effective (or cannot check),
    ///   is not fired and its in-flight runs are left alone; a `Skipped`
    ///   row with `skipped_reason = "OwnerNotEffective"` (or
    ///   `"OwnerCheckFailed"`) is returned with `skipped = true`. Otherwise
    ///   every in-flight run is flipped to `Replaced`, and the
    ///   [`ServerHooks`] are asked to cancel each one's downstream task, as
    ///   the REST trigger and the Runner's own `Replace` do. A cancel that
    ///   fails is logged and the run stays `Replaced`. Without server
    ///   hooks, a trigger that would replace a run with a downstream task
    ///   is refused ([`ToolError::Unsupported`]) before anything changes,
    ///   since nothing else would stop that task.
    pub async fn trigger(
        &self,
        id: &str,
        payload: TriggerInput,
    ) -> Result<TriggerOutput, ToolError> {
        let task = self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        let now = Utc::now();
        let mut replaced_run_ids: Vec<String> = Vec::new();
        match task.concurrency_policy {
            ConcurrencyPolicy::Allow => {}
            ConcurrencyPolicy::Forbid => {
                if self.store.has_in_flight_run(&self.org_id, &task.id).await? {
                    return self.record_skipped_trigger(&task, now, "ConcurrencyForbid").await;
                }
            }
            ConcurrencyPolicy::Replace => {
                // The owner check comes before the policy acts: a trigger
                // of a task whose owner is retired or no longer effective
                // must not replace, and so cancel, the in-flight run its
                // `on_retire` may let finish. Under `Allow` and `Forbid` no
                // in-flight run is touched, and the Runner checks the owner
                // of the new run when it dispatches it.
                if let Some(reason) = self.owner_skip_reason(&task).await {
                    return self.record_skipped_trigger(&task, now, reason).await;
                }
                let in_flight = self.store.list_in_flight_run_ids(&self.org_id, &task.id).await?;
                self.refuse_uncancellable_replace(&in_flight)?;
                for (old_run_id, target_task_id) in &in_flight {
                    self.store.mark_run_replaced(&self.org_id, old_run_id, now).await?;
                    // Cancel right after the flip, run by run: a storage
                    // error on a later run leaves no replaced task running.
                    if let Some(task_id) = target_task_id.as_deref() {
                        self.cancel_replaced_task(old_run_id, task_id).await;
                    }
                    replaced_run_ids.push(old_run_id.clone());
                }
            }
        }

        let run_id = Uuid::now_v7().to_string();
        let extras_pointer = if payload.override_prompt.is_some() || !payload.labels.is_empty() {
            Some(ScheduledTaskRunExtras {
                id: Uuid::now_v7().to_string(),
                run_id: run_id.clone(),
                org_id: self.org_id.clone(),
                override_prompt: payload.override_prompt.clone(),
                labels: payload.labels.clone(),
                created_at: now,
            })
        } else {
            None
        };
        // The run and its extras are inserted in one transaction: the Runner
        // dispatches a Pending run as soon as it sees it, so it must never see
        // one whose override is not there yet.
        let metadata = match &extras_pointer {
            Some(extras) => serde_json::json!({
                "override_prompt_id": extras.id,
                "labels": extras.labels,
                "trigger_origin": "manager_tool",
            }),
            None => serde_json::json!({ "trigger_origin": "manager_tool" }),
        };
        let final_run = ScheduledTaskRun {
            id: run_id.clone(),
            scheduled_task_id: task.id.clone(),
            org_id: self.org_id.clone(),
            fire_at: now,
            started_at: None,
            ended_at: None,
            state: RunState::Pending,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: Some(metadata),
            created_at: now,
        };
        match &extras_pointer {
            Some(extras) => self.store.create_run_with_extras(&final_run, extras).await?,
            None => self.store.create_run(&final_run).await?,
        }

        self.wake_runner();
        Ok(TriggerOutput {
            run: final_run,
            replaced_run_ids,
            skipped: false,
        })
    }

    /// `manager.scheduled_task.delete` -- soft-delete (`status = Disabled`).
    pub async fn delete(&self, id: &str) -> Result<(), ToolError> {
        // Existence check first so unknown ids surface NotFound rather
        // than the store's generic "not found in tenant" error.
        let _ = self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        self.store.delete_task(&self.org_id, id).await?;
        self.wake_runner();
        Ok(())
    }

    /// `manager.scheduled_task.show_runs` -- the most recent `limit`
    /// run rows for the task, newest first.
    pub async fn show_runs(
        &self,
        id: &str,
        limit: u32,
    ) -> Result<Vec<ScheduledTaskRun>, ToolError> {
        // Existence check for NotFound semantics.
        let _ = self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        let runs = self.store.list_runs(&self.org_id, id, limit).await?;
        Ok(runs)
    }

    /// `manager.scheduled_task.cancel_run` -- flip a single run row to
    /// `Cancelled`.  Idempotent on rows already in a terminal state
    /// (returns the row unchanged).
    pub async fn cancel_run(&self, id: &str, run_id: &str) -> Result<ScheduledTaskRun, ToolError> {
        // Parent existence first.
        let _ = self.store.get_task(&self.org_id, id).await?.ok_or(ToolError::NotFound)?;
        let run = self.store.get_run(&self.org_id, run_id).await?.ok_or(ToolError::NotFound)?;
        if run.scheduled_task_id != id {
            return Err(ToolError::NotFound);
        }
        if run.state.is_terminal() {
            return Ok(run);
        }
        let now = Utc::now();
        self.store
            .update_run_state(&self.org_id, run_id, RunState::Cancelled, Some(now), None)
            .await?;
        let updated = self.store.get_run(&self.org_id, run_id).await?.ok_or(ToolError::NotFound)?;
        Ok(updated)
    }

    /// `manager.scheduled_task.parse_natural` -- translate a human
    /// description into a [`ScheduleSpec`] + preview the next five
    /// wall-clock fires.
    ///
    /// This call is pure: no DB interaction, no wake-up.
    pub fn parse_natural(&self, input: &str) -> Result<ParsedScheduleOutput, ToolError> {
        let spec = parse_natural_inner(input)?;
        let next_fires = preview_fires(&spec, Utc::now(), SHOW_NEXT_FIRES)?;
        let human_echo = describe_spec(&spec);
        Ok(ParsedScheduleOutput {
            spec,
            human_echo,
            next_fires,
        })
    }
}

// ---------------------------------------------------------------------
// Human-readable echo of a ScheduleSpec
// ---------------------------------------------------------------------

/// Build a single-sentence English description of `spec`.  Used by
/// [`ScheduledTaskTools::parse_natural`] so the manager agent can echo
/// the parsed shape back to the operator.
fn describe_spec(spec: &ScheduleSpec) -> String {
    let tz_suffix = if spec.timezone == "UTC" {
        String::from(" UTC")
    } else {
        format!(" {tz} time", tz = spec.timezone)
    };
    let body = match &spec.trigger {
        ScheduleTrigger::Cron { expression } => describe_cron(expression),
        ScheduleTrigger::Interval { every_secs, .. } => describe_interval(*every_secs),
        ScheduleTrigger::RRule { rule } => format!("RRULE: {rule}"),
        // An instant carries its own offset: no zone suffix applies.
        ScheduleTrigger::At { at } => {
            return format!(
                "Runs once at {}",
                at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            );
        }
    };
    format!("Runs {body}{tz_suffix}")
}

use ah_domain_types::scheduled_task::ScheduleTrigger;

/// A one-shot task that has fired is finished: pausing or resuming it would
/// either re-arm a fire that already happened or hide that it did.
fn refuse_completed(task: &ScheduledTask) -> Result<(), ToolError> {
    if task.status == ScheduledTaskStatus::Completed {
        return Err(ToolError::InvalidInput(
            "the task is a completed one-shot: it never fires again".into(),
        ));
    }
    Ok(())
}

fn describe_cron(expr: &str) -> String {
    // Best-effort English rendering of the cron patterns the natural-
    // language parser can produce.  Anything else falls through to the
    // raw expression so the manager agent still has something to show.
    match expr {
        "0 * * * *" => "every hour at minute 0".to_string(),
        "0 0 * * *" => "every day at midnight".to_string(),
        "0 0 * * 0" => "every Sunday at midnight".to_string(),
        "0 0 1 * *" => "on the 1st of every month at midnight".to_string(),
        "0 0 1 1 *" => "on January 1st at midnight".to_string(),
        "* * * * *" => "every minute".to_string(),
        other => describe_simple_at_cron(other).unwrap_or_else(|| format!("cron {other}")),
    }
}

fn describe_simple_at_cron(expr: &str) -> Option<String> {
    // Handles the parser's "<min> <hour> * * <dow>" outputs.
    let parts: Vec<&str> = expr.split_whitespace().collect();
    if parts.len() != 5 {
        return None;
    }
    let minute: u32 = parts[0].parse().ok()?;
    let hour: u32 = parts[1].parse().ok()?;
    if parts[2] != "*" || parts[3] != "*" {
        return None;
    }
    let dow = parts[4];
    let time_str = format_12h(hour, minute);
    let subject = match dow {
        "*" => "every day".to_string(),
        "1-5" => "every weekday".to_string(),
        s => {
            let names: Vec<&str> = s
                .split(',')
                .filter_map(|n| match n {
                    "0" => Some("Sunday"),
                    "1" => Some("Monday"),
                    "2" => Some("Tuesday"),
                    "3" => Some("Wednesday"),
                    "4" => Some("Thursday"),
                    "5" => Some("Friday"),
                    "6" => Some("Saturday"),
                    _ => None,
                })
                .collect();
            if names.is_empty() {
                return None;
            }
            format!("every {}", names.join(", "))
        }
    };
    Some(format!("{subject} at {time_str}"))
}

fn format_12h(hour: u32, minute: u32) -> String {
    let (h12, suffix) = match hour {
        0 => (12, "AM"),
        1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        13..=23 => (hour - 12, "PM"),
        _ => (hour, "AM"),
    };
    if minute == 0 {
        format!("{h12}:00 {suffix}")
    } else {
        format!("{h12}:{minute:02} {suffix}")
    }
}

fn describe_interval(every_secs: u64) -> String {
    if every_secs == 0 {
        return "every 0 seconds".to_string();
    }
    if every_secs.is_multiple_of(86_400) {
        let n = every_secs / 86_400;
        return if n == 1 {
            "every day".to_string()
        } else {
            format!("every {n} days")
        };
    }
    if every_secs.is_multiple_of(3_600) {
        let n = every_secs / 3_600;
        return if n == 1 {
            "every hour".to_string()
        } else {
            format!("every {n} hours")
        };
    }
    if every_secs.is_multiple_of(60) {
        let n = every_secs / 60;
        return if n == 1 {
            "every minute".to_string()
        } else {
            format!("every {n} minutes")
        };
    }
    if every_secs == 1 {
        "every second".to_string()
    } else {
        format!("every {every_secs} seconds")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_interval_humanises_common_periods() {
        assert_eq!(describe_interval(60), "every minute");
        assert_eq!(describe_interval(120), "every 2 minutes");
        assert_eq!(describe_interval(3_600), "every hour");
        assert_eq!(describe_interval(7_200), "every 2 hours");
        assert_eq!(describe_interval(86_400), "every day");
        assert_eq!(describe_interval(15), "every 15 seconds");
    }

    #[test]
    fn describe_cron_renders_simple_patterns() {
        assert_eq!(describe_cron("0 9 * * 1-5"), "every weekday at 9:00 AM");
        assert_eq!(describe_cron("30 14 * * 1"), "every Monday at 2:30 PM");
        assert_eq!(describe_cron("0 0 * * *"), "every day at midnight");
        assert_eq!(describe_cron("0 * * * *"), "every hour at minute 0");
    }

    #[test]
    fn describe_spec_appends_timezone_suffix() {
        let spec = ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 9 * * 1-5".into(),
            },
            timezone: "Europe/Berlin".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        };
        assert_eq!(
            describe_spec(&spec),
            "Runs every weekday at 9:00 AM Europe/Berlin time"
        );
    }

    #[test]
    fn describe_spec_uses_bare_utc() {
        let spec = ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: 7_200,
                anchor_at: None,
            },
            timezone: "UTC".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        };
        assert_eq!(describe_spec(&spec), "Runs every 2 hours UTC");
    }
}
