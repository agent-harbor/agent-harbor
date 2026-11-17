// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scheduled Tasks REST surface (Milestone S.2).
//!
//! Exposes the [`ScheduledTasksStore`] (S.1) over the public REST API.
//! All endpoints are tenant-scoped via the standard
//! [`TenantContext`] extension installed by the rest-server's tenant
//! middleware -- the REST body's `org_id` field is deliberately
//! ignored so callers cannot spoof another tenant by sending a bogus
//! value.
//!
//! # Endpoints
//!
//! - `POST   /api/v1/scheduled-tasks`        — create a new task (201).
//! - `GET    /api/v1/scheduled-tasks`        — list tasks for the
//!   tenant.  Query params: `include_disabled`, `paused`.
//! - `GET    /api/v1/scheduled-tasks/{id}`   — fetch a single task.
//! - `PATCH  /api/v1/scheduled-tasks/{id}`   — partial update.
//! - `DELETE /api/v1/scheduled-tasks/{id}`   — soft delete (204).
//!
//! # Validation
//!
//! - `serde` rejects unknown enum variants (`trigger.kind`,
//!   `concurrency_policy`, `misfire_policy.kind`) with `400 Bad Request`
//!   via the `Json` extractor.
//! - Missing required fields surface as `400` (axum's default `422`
//!   for `Json` decoding is mapped to `400` by the contract).
//! - GET / PATCH / DELETE on an unknown id return `404`.  Cross-tenant
//!   lookups return the same `404` so cross-tenant existence is not
//!   disclosed.
//! - A POST whose `(org_id, name)` collides with an existing row
//!   returns `409 Conflict`.
//!
//! - A create or a `PATCH` whose schedule does not evaluate (a bad cron
//!   expression, an unknown timezone, `jitter_secs` above the host cap of
//!   [`DEFAULT_JITTER_CAP_SECS`]) answers `400` with
//!   `{"error": "scheduled_task_schedule_invalid", "kind", "detail"}`, as
//!   `validate-schedule` does.
//!
//! # `next_fire_at`
//!
//! Every write that can change when a task fires computes `next_fire_at`
//! through [`scheduled_next_fire_at`] (anchored and jittered per task, the
//! helper the manager-agent tools and the Runner share) from the server's
//! scheduled-task clock ([`AppState::scheduled_tasks_clock`]): creation, a
//! `PATCH` of `schedule`, `status` or `paused_until`, `pause` (which clears
//! it) and `resume`. The Runner fires only rows whose `next_fire_at` is due
//! (issue `2026-10-11-rest-created-scheduled-tasks-never-fire`).
//!
//! [1]: ../../../../../specs/Scheduled-Tasks.md

use ah_domain_types::practice_owner::RESERVED_NAME_PREFIX;
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskOwner, ScheduledTaskRun, ScheduledTaskRunExtras, ScheduledTaskSpec,
    ScheduledTaskStatus,
};
use ah_local_db::{ScheduledTasksDbError, ScheduledTasksStore, TenantContext, WakeupKind};
use ah_scheduled_tasks_parser::{
    DEFAULT_JITTER_CAP_SECS, ScheduleError, check_jitter, check_one_shot, preview_fires,
    preview_fires_for_task, scheduled_next_fire_at,
};
use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::AppState;

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

fn store<'a>(state: &'a AppState, tenant_ctx: &'a TenantContext) -> ScheduledTasksStore<'a> {
    ScheduledTasksStore::for_database(state.db.as_ref(), tenant_ctx)
}

/// "Now" on the scheduled-task clock the Runner also reads.
fn clock_now(state: &AppState) -> DateTime<Utc> {
    state.scheduled_tasks_clock.now()
}

/// The `next_fire_at` `task` should carry at `now` (see the module docs),
/// after checking its jitter against the host cap; a schedule that does not
/// evaluate is the error the caller answers `400` with
/// ([`schedule_error_response`]).
fn computed_next_fire_at(
    task: &ScheduledTask,
    now: DateTime<Utc>,
) -> Result<Option<DateTime<Utc>>, ScheduleError> {
    check_jitter(&task.schedule, DEFAULT_JITTER_CAP_SECS)?;
    // A retired practice-owned task never fires: nothing re-arms it but its
    // revival by reconciliation.
    if task.retired_at.is_some() {
        return Ok(None);
    }
    scheduled_next_fire_at(task, now)
}

fn db_error(err: ScheduledTasksDbError) -> axum::response::Response {
    tracing::warn!(error = %err, "scheduled-tasks store error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "store_error",
            "detail": err.to_string(),
        })),
    )
        .into_response()
}

/// The refusal of an edit of a practice-owned task's managed `field`
/// (`recurrence`, `target`, `concurrency_policy`, `owner`, `scope`, or
/// `delete`): `409` naming the owning Extension and, when the field comes
/// from an option, that option (`specs/Scheduled-Tasks.md` § "Planned
/// Changes: Extension-Owned Schedules", item 1).
fn owned_refusal(
    task: &ScheduledTask,
    owner: &ScheduledTaskOwner,
    field: &str,
) -> axum::response::Response {
    tracing::info!(
        task_id = %task.id,
        owner = %owner.key,
        field,
        "refused an edit of a practice-owned scheduled task"
    );
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "scheduled_task_managed",
            "id": task.id,
            "field": field,
            "extension": owner.key.extension,
            "extension_title": owner.display_name(),
            "option": owner.controls.get(field),
            "detail": owner.refusal(field),
        })),
    )
        .into_response()
}

/// The managed field a `PATCH` of a practice-owned task would change, if any:
/// its recurrence, target and concurrency policy come from the Extension's
/// manifest and options, its name from its owner key, and `Disabled` is the
/// soft delete an owned task refuses. Everything else (pause and resume,
/// `paused_until`, the misfire and retention policies, the timeout and
/// notification flags, the description) stays the operator's.
fn managed_field_in(
    payload: &PatchScheduledTaskRequest,
    current: &ScheduledTask,
) -> Option<&'static str> {
    if payload.owner.is_some() {
        return Some("owner");
    }
    if payload.workspace_uid.as_ref().is_some_and(|uid| *uid != current.workspace_uid)
        || payload.repository_id.is_some_and(|id| id != current.repository_id)
    {
        return Some("scope");
    }
    if payload.schedule.as_ref().is_some_and(|schedule| *schedule != current.schedule) {
        return Some("recurrence");
    }
    if payload.target.as_ref().is_some_and(|target| *target != current.target) {
        return Some("target");
    }
    if payload
        .concurrency_policy
        .is_some_and(|policy| policy != current.concurrency_policy)
    {
        return Some("concurrency_policy");
    }
    if payload.name.as_ref().is_some_and(|name| *name != current.name) {
        return Some("owner");
    }
    if payload.status == Some(ScheduledTaskStatus::Disabled) {
        return Some("delete");
    }
    None
}

/// `400` when `uid` is not a `ws_<ULID>` workspace identity.
fn invalid_workspace_uid(uid: Option<&str>) -> Option<axum::response::Response> {
    let uid = uid?;
    let error = ah_core::workspace::WorkspaceUid::parse(uid).err()?;
    Some(
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "scheduled_task_workspace_invalid",
                "detail": format!("workspace_uid {uid:?} is not a workspace identity: {error}"),
            })),
        )
            .into_response(),
    )
}

fn reserved_name(name: &str) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": "scheduled_task_name_reserved",
            "detail": format!(
                "scheduled task names starting with {RESERVED_NAME_PREFIX:?} are reserved for \
                 practice-owned schedules; {name:?} cannot be used"
            ),
        })),
    )
        .into_response()
}

fn not_found(id: &str) -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "scheduled_task_not_found",
            "id": id,
        })),
    )
        .into_response()
}

/// `409` for an action on a one-shot (`at`) task that already fired: it is
/// finished and never fires again, so it cannot be paused, resumed,
/// triggered or edited; the caller creates a new one.
fn completed_refusal(task: &ScheduledTask, action: &str) -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "scheduled_task_completed",
            "id": task.id,
            "detail": format!(
                "the task is a completed one-shot: it fired once and never fires again, so it \
                 cannot be {action}; create a new one"
            ),
        })),
    )
        .into_response()
}

/// `400` for a request that sets `status` to `Completed`: only a one-shot's
/// own fire completes it.
fn completed_not_settable() -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": "scheduled_task_completed_not_settable",
            "detail": "a task is completed only by the fire of its one-shot (`at`) schedule",
        })),
    )
        .into_response()
}

fn conflict(detail: &str) -> axum::response::Response {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "error": "scheduled_task_duplicate_name",
            "detail": detail,
        })),
    )
        .into_response()
}

/// Detect the `UNIQUE (org_id, name)` violation surfaced by the
/// store as a generic [`ScheduledTasksDbError::Sqlx`] error.  Mirrors
/// the helper in [`ah_local_db::scheduled_tasks`] but specialised for
/// the `scheduled_tasks` table.
fn is_duplicate_name(err: &ScheduledTasksDbError) -> bool {
    let s = err.to_string().to_ascii_lowercase();
    s.contains("unique constraint") || s.contains("unique violation") || s.contains("duplicate key")
}

// ---------------------------------------------------------------------
// Request / response DTOs
// ---------------------------------------------------------------------

/// Body shape for `POST /api/v1/scheduled-tasks`.  Server-allocated
/// fields (`id`, timestamps, scheduler bookkeeping) are deliberately
/// absent — they are filled in here.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateScheduledTaskRequest {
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
    /// Defaults to `Enabled`.  Honored when the caller wants to seed
    /// the task in `Paused` (e.g. by the manager-agent before flipping
    /// the wake-on date).
    #[serde(default = "default_status")]
    pub status: ScheduledTaskStatus,
    /// Honored when `status = Paused` to pin an auto-resume timestamp.
    #[serde(default)]
    pub paused_until: Option<DateTime<Utc>>,
    /// Phase S.8 per-task timeout (see
    /// [`ScheduledTask::timeout_secs`]).  Defaults to `None`
    /// (no timeout watcher).
    #[serde(default)]
    pub timeout_secs: Option<u32>,
    /// Phase S.8 notify-on-failure flag (see
    /// [`ScheduledTask::notify_on_failure`]).  Defaults to `false`.
    #[serde(default)]
    pub notify_on_failure: bool,
    /// The workspace the task is for (`ws_<ULID>`); `None` names none.
    #[serde(default)]
    pub workspace_uid: Option<String>,
    /// The catalog repository the task is for (`repos.id`).
    #[serde(default)]
    pub repository_id: Option<i64>,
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

/// Query string shape for `GET /api/v1/scheduled-tasks`.
///
/// `workspace_id` filters on the workspace a task is instantiated for, and
/// `include_retired` shows the practice-owned tasks reconciliation retired.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListScheduledTasksQuery {
    #[serde(default)]
    pub include_disabled: bool,
    /// When `Some(true)`, return only rows in `status = Paused`.  When
    /// `Some(false)`, return only rows NOT in `Paused`.  When `None`,
    /// no filter on `paused`.
    #[serde(default)]
    pub paused: Option<bool>,
    /// Only the tasks instantiated for this workspace (`ws_<ULID>`): a
    /// practice-owned task records the workspace of its scope
    /// ([`ScheduledTask::workspace_uid`]); a manual task names none.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Include practice-owned tasks reconciliation retired
    /// ([`ScheduledTask::retired_at`]). Defaults to `false`.
    #[serde(default)]
    pub include_retired: bool,
}

/// Body shape for `PATCH /api/v1/scheduled-tasks/{id}`.
///
/// Every field is optional; an absent field means "leave the stored
/// row's value alone".  For the nullable-replaceable fields
/// (`description`, `paused_until`) we use `Option<Option<T>>` so a
/// client can distinguish "omit" (leave alone) from "null" (clear the
/// stored value).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PatchScheduledTaskRequest {
    #[serde(default)]
    pub name: Option<String>,
    /// Tristate: absent → leave alone; `Some(None)` → set to NULL;
    /// `Some(Some(v))` → set to `v`.
    #[serde(default, deserialize_with = "deserialize_optional_optional")]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub status: Option<ScheduledTaskStatus>,
    #[serde(default, deserialize_with = "deserialize_optional_optional")]
    pub paused_until: Option<Option<DateTime<Utc>>>,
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
    /// Tristate: omit → unchanged; `null` → clear (no timeout);
    /// number → set the watcher deadline (seconds).
    #[serde(default, deserialize_with = "deserialize_optional_optional")]
    pub timeout_secs: Option<Option<u32>>,
    /// Notification toggle.  Absent → unchanged.
    #[serde(default)]
    pub notify_on_failure: Option<bool>,
    /// The workspace scope (`ws_<ULID>`). Tristate. Refused on a
    /// practice-owned task, whose scope is its owner key's.
    #[serde(default, deserialize_with = "deserialize_optional_optional")]
    pub workspace_uid: Option<Option<String>>,
    /// The repository scope (`repos.id`). Tristate. Refused on a
    /// practice-owned task.
    #[serde(default, deserialize_with = "deserialize_optional_optional")]
    pub repository_id: Option<Option<i64>>,
    /// Accepted only to be refused: a task's owner is set by reconciliation
    /// alone.
    #[serde(default)]
    pub owner: Option<serde_json::Value>,
}

/// Helper for the tristate `Option<Option<T>>` PATCH semantics.
///
/// `#[serde(default)]` makes serde fill `Option<Option<T>>` with
/// `None` when the field is absent from the JSON body.  When the
/// field IS present with a JSON `null` value, default serde behaviour
/// also yields `None` -- but we want it to yield `Some(None)` so the
/// handler can tell "omit" from "set to null" apart.  This helper
/// forces the latter shape.
fn deserialize_optional_optional<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

// ---------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------

/// `POST /api/v1/scheduled-tasks` — create a new scheduled task.
///
/// Returns `201 Created` on success.  Duplicate `(org_id, name)`
/// surfaces as `409 Conflict`; malformed JSON / unknown enum variants
/// surface as `400 Bad Request` via the [`Json`] extractor.
pub async fn create_scheduled_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(payload): Json<CreateScheduledTaskRequest>,
) -> impl IntoResponse {
    if payload.name.starts_with(RESERVED_NAME_PREFIX) {
        return reserved_name(&payload.name);
    }
    if payload.status == ScheduledTaskStatus::Completed {
        return completed_not_settable();
    }
    let now = clock_now(&state);
    if let Err(error) = check_one_shot(&payload.schedule, now) {
        return schedule_error_response(error);
    }
    let mut task = ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: tenant_ctx.org_id().as_str().to_string(),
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
        timeout_secs: payload.timeout_secs,
        notify_on_failure: payload.notify_on_failure,
        created_at: now,
        updated_at: now,
        workspace_uid: payload.workspace_uid,
        repository_id: payload.repository_id,
        owner: None,
        retired_at: None,
    };
    if let Some(response) = invalid_workspace_uid(task.workspace_uid.as_deref()) {
        return response;
    }
    task.next_fire_at = match computed_next_fire_at(&task, now) {
        Ok(next) => next,
        Err(error) => return schedule_error_response(error),
    };
    match store(&state, &tenant_ctx).create_task(&task).await {
        Ok(()) => {
            // The Runner's sleep horizon may lie past the new task's first
            // fire.
            wake_runner(&state);
            (
                StatusCode::CREATED,
                Json(serde_json::to_value(task).unwrap()),
            )
                .into_response()
        }
        Err(e) => {
            if is_duplicate_name(&e) {
                conflict(&format!(
                    "a scheduled task with name {:?} already exists in tenant",
                    task.name
                ))
            } else {
                db_error(e)
            }
        }
    }
}

/// `GET /api/v1/scheduled-tasks` — list scheduled tasks for the
/// tenant.  `include_disabled` and `paused` are honored in-handler
/// after the store fetches the row set (S.1's store only takes the
/// `include_disabled` toggle today).
pub async fn list_scheduled_tasks(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(params): Query<ListScheduledTasksQuery>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str();
    match store(&state, &tenant_ctx).list_tasks(org_id, params.include_disabled).await {
        Ok(mut items) => {
            // Retired practice-owned tasks are hidden unless asked for, like
            // soft-deleted ones; they stay readable by id with their history.
            if !params.include_retired {
                items.retain(|t| t.retired_at.is_none());
            }
            if let Some(workspace_id) = params.workspace_id.as_deref() {
                items.retain(|t| t.workspace_uid.as_deref() == Some(workspace_id));
            }
            if let Some(want_paused) = params.paused {
                items.retain(|t| {
                    let is_paused = matches!(t.status, ScheduledTaskStatus::Paused);
                    is_paused == want_paused
                });
            }
            #[derive(Serialize)]
            struct Body {
                items: Vec<ScheduledTask>,
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(Body { items }).unwrap()),
            )
                .into_response()
        }
        Err(e) => db_error(e),
    }
}

/// `GET /api/v1/scheduled-tasks/{id}` — fetch a single scheduled task.
///
/// Returns `404 Not Found` for unknown ids and for ids belonging to a
/// different tenant (the existence-leak guard).
pub async fn get_scheduled_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store(&state, &tenant_ctx).get_task(tenant_ctx.org_id().as_str(), &id).await {
        Ok(Some(task)) => {
            (StatusCode::OK, Json(serde_json::to_value(task).unwrap())).into_response()
        }
        Ok(None) => not_found(&id),
        Err(e) => db_error(e),
    }
}

/// `PATCH /api/v1/scheduled-tasks/{id}` — partial update.
///
/// Only fields present in the body update the stored row; absent
/// fields stay untouched.  An empty body is a no-op that returns 200
/// with the current row.
pub async fn patch_scheduled_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<PatchScheduledTaskRequest>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    // Load current row so we can apply the partial patch on top.
    let mut current = match store(&state, &tenant_ctx).get_task(&org_id, &id).await {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    };
    if payload.status == Some(ScheduledTaskStatus::Completed) {
        return completed_not_settable();
    }
    if current.status == ScheduledTaskStatus::Completed
        && (payload.schedule.is_some()
            || payload.status.is_some()
            || payload.paused_until.is_some()
            || payload.target.is_some())
    {
        return completed_refusal(&current, "changed");
    }
    if let Some(owner) = current.owner.as_ref() {
        if let Some(field) = managed_field_in(&payload, &current) {
            return owned_refusal(&current, owner, field);
        }
    } else if payload
        .name
        .as_deref()
        .is_some_and(|name| name.starts_with(RESERVED_NAME_PREFIX))
    {
        return reserved_name(payload.name.as_deref().unwrap_or_default());
    } else if payload.owner.is_some() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "scheduled_task_owner_not_settable",
                "detail": "a scheduled task's owner is set only by practice reconciliation",
            })),
        )
            .into_response();
    }
    if let Some(Some(uid)) = payload.workspace_uid.as_ref() {
        if let Some(response) = invalid_workspace_uid(Some(uid)) {
            return response;
        }
    }
    if let Some(workspace_uid) = payload.workspace_uid.clone() {
        current.workspace_uid = workspace_uid;
    }
    if let Some(repository_id) = payload.repository_id {
        current.repository_id = repository_id;
    }
    if let Some(name) = payload.name {
        current.name = name;
    }
    if let Some(description) = payload.description {
        current.description = description;
    }
    let payload_schedule_changed = payload.schedule.is_some();
    // A change to when the task may fire recomputes `next_fire_at` below.
    let fire_time_changed = payload.schedule.is_some()
        || payload.status.is_some_and(|status| status != current.status)
        || payload.paused_until.is_some_and(|until| until != current.paused_until);
    if let Some(status) = payload.status {
        current.status = status;
    }
    if let Some(paused_until) = payload.paused_until {
        current.paused_until = paused_until;
    }
    if let Some(schedule) = payload.schedule {
        current.schedule = schedule;
    }
    if let Some(target) = payload.target {
        current.target = target;
    }
    if let Some(concurrency_policy) = payload.concurrency_policy {
        current.concurrency_policy = concurrency_policy;
    }
    if let Some(misfire_policy) = payload.misfire_policy {
        current.misfire_policy = misfire_policy;
    }
    if let Some(history_retention) = payload.history_retention {
        current.history_retention = history_retention;
    }
    if let Some(timeout_secs) = payload.timeout_secs {
        current.timeout_secs = timeout_secs;
    }
    if let Some(notify_on_failure) = payload.notify_on_failure {
        current.notify_on_failure = notify_on_failure;
    }
    let now = clock_now(&state);
    if payload_schedule_changed {
        if let Err(error) = check_one_shot(&current.schedule, now) {
            return schedule_error_response(error);
        }
    }
    if fire_time_changed {
        current.next_fire_at = match computed_next_fire_at(&current, now) {
            Ok(next) => next,
            Err(error) => return schedule_error_response(error),
        };
    }
    current.updated_at = now;
    match store(&state, &tenant_ctx).update_task(&current).await {
        Ok(()) => {
            // Phase S.4 follow-on Wave B: cross-host wakeup.  Emit the
            // DB-backed signal FIRST so a Runner on a different host
            // observes the touch on its next poll iteration (drained
            // within `wakeup_burst_interval` -- default 50 ms -- when
            // any signal has been seen recently).  The in-process
            // `wakeup_tx` send below remains the latency-optimisation
            // for co-located Runners.
            //
            // We always emit on a successful PATCH (not just when
            // `schedule_changed`) because a change to `status`,
            // `paused_until`, `concurrency_policy`, `timeout_secs`,
            // etc. equally invalidates the Runner's cached
            // `next_fire_at` / due-now decision.
            if let Err(e) = store(&state, &tenant_ctx)
                .emit_wakeup_signal(
                    &org_id,
                    Some(&current.id),
                    WakeupKind::Patch,
                    current.updated_at,
                )
                .await
            {
                tracing::warn!(
                    error = %e,
                    task_id = %current.id,
                    "scheduled-tasks PATCH: emit_wakeup_signal failed; cross-host wakeup may be delayed"
                );
            }
            if let Some(tx) = state.scheduled_tasks_wakeup_tx.as_ref() {
                let _ = tx.send(());
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(&current).unwrap()),
            )
                .into_response()
        }
        Err(e) => db_error(e),
    }
}

/// `DELETE /api/v1/scheduled-tasks/{id}` — soft delete.
///
/// Flips `status` to `Disabled` and returns `204 No Content`.  The row
/// stays in the table so the FK target for `scheduled_task_runs`
/// survives.  Subsequent GETs still find the row (with the disabled
/// status); LIST hides it unless `?include_disabled=true` is set.
pub async fn delete_scheduled_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str();
    // Look up first so a missing row returns 404 rather than the
    // store's generic "not found in tenant" 500.
    match store(&state, &tenant_ctx).get_task(org_id, &id).await {
        Ok(Some(task)) => {
            if let Some(owner) = task.owner.as_ref() {
                return owned_refusal(&task, owner, "delete");
            }
        }
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    }
    match store(&state, &tenant_ctx).delete_task(org_id, &id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// Phase S.3: schedule-validation + next-fires endpoints
// ---------------------------------------------------------------------

/// Body shape for `POST /api/v1/scheduled-tasks/validate-schedule`.
#[derive(Debug, Clone, Deserialize)]
pub struct ValidateScheduleRequest {
    /// The schedule the client wants parsed.  Server parses cron /
    /// interval / RRULE on the wire shape (no DB write).
    pub schedule: ScheduleSpec,
    /// Optional cursor; defaults to "now" when absent.
    #[serde(default)]
    pub after: Option<DateTime<Utc>>,
    /// Optional preview count; defaults to 5, capped at 100 (the
    /// parser-crate constant).
    #[serde(default)]
    pub count: Option<u32>,
}

/// Response shape for the validate-schedule endpoint.  Echoes the
/// parsed spec so clients (e.g. WebUI) can confirm normalisation
/// (e.g. timezone default, jitter cap), plus the preview fires.
#[derive(Debug, Clone, Serialize)]
pub struct ValidateScheduleResponse {
    pub parsed: ScheduleSpec,
    pub next_fires: Vec<DateTime<Utc>>,
}

/// Query string for `GET /api/v1/scheduled-tasks/{id}/next-fires`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NextFiresQuery {
    /// Number of upcoming fires to return.  Defaults to 5, capped at
    /// 100 by the parser-crate constant.
    #[serde(default)]
    pub count: Option<u32>,
}

fn schedule_error_response(err: ScheduleError) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": "scheduled_task_schedule_invalid",
            "kind": err.kind(),
            "detail": err.to_string(),
        })),
    )
        .into_response()
}

/// `POST /api/v1/scheduled-tasks/validate-schedule` — parse a
/// candidate schedule + return the next N fires.  Stateless; no DB
/// write.  On parse error returns 400 with an `error.kind` tag.
pub async fn validate_schedule(
    Extension(_tenant_ctx): Extension<TenantContext>,
    State(_state): State<AppState>,
    Json(payload): Json<ValidateScheduleRequest>,
) -> impl IntoResponse {
    let after = payload.after.unwrap_or_else(|| clock_now(&_state));
    let count = payload.count.unwrap_or(5);
    if let Err(e) = check_jitter(&payload.schedule, DEFAULT_JITTER_CAP_SECS) {
        return schedule_error_response(e);
    }
    match preview_fires(&payload.schedule, after, count) {
        Ok(next_fires) => {
            let body = ValidateScheduleResponse {
                parsed: payload.schedule,
                next_fires,
            };
            (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
        }
        Err(e) => schedule_error_response(e),
    }
}

/// `GET /api/v1/scheduled-tasks/{id}/next-fires?count=N` — return the
/// next N upcoming fires for the persisted schedule.  404 on unknown
/// id; 400 when the stored schedule fails to parse (the data was
/// stored opaquely by S.2 because S.2 ships without the parser).
pub async fn next_fires(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<NextFiresQuery>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str();
    let task = match store(&state, &tenant_ctx).get_task(org_id, &id).await {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    };
    let count = params.count.unwrap_or(5);
    match preview_fires_for_task(&task, clock_now(&state), count) {
        Ok(fires) => (StatusCode::OK, Json(serde_json::to_value(fires).unwrap())).into_response(),
        Err(e) => schedule_error_response(e),
    }
}

// ---------------------------------------------------------------------
// Phase S.5: read-only run-history endpoints
// ---------------------------------------------------------------------

/// Query string for `GET /api/v1/scheduled-tasks/{id}/runs`.
///
/// All fields are optional:
///
/// * `since` -- RFC3339 timestamp; the handler returns runs whose
///   `created_at >= since`.  Used by the WebUI's "show me runs since
///   I last looked" filter.
/// * `state` -- one of the [`RunState`] variants (case-sensitive
///   stable on-disk tag, e.g. `Running`, `Skipped`).  Filters the
///   result to runs in that state.
/// * `limit` -- maximum number of runs to return.  Defaults to 50;
///   capped at 500 by [`RUNS_LIMIT_CAP`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListScheduledTaskRunsQuery {
    #[serde(default)]
    pub since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Default limit for [`list_scheduled_task_runs`] when the caller
/// doesn't supply one.
pub const DEFAULT_RUNS_LIMIT: u32 = 50;

/// Hard cap on `limit` so a misbehaving client can't blow up memory.
pub const RUNS_LIMIT_CAP: u32 = 500;

fn invalid_state(state: &str) -> axum::response::Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": "scheduled_task_run_invalid_state_filter",
            "detail": format!("unknown run state filter: {state:?}"),
        })),
    )
        .into_response()
}

fn run_not_found(run_id: &str) -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "scheduled_task_run_not_found",
            "run_id": run_id,
        })),
    )
        .into_response()
}

/// `GET /api/v1/scheduled-tasks/{id}/runs` -- list the run-history
/// for a scheduled task.  Tenant-scoped via the standard
/// [`TenantContext`] extension.
///
/// Returns `404 Not Found` when the parent task does not exist (or
/// belongs to a different tenant -- same response code so cross-tenant
/// existence is not leaked).
pub async fn list_scheduled_task_runs(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(params): Query<ListScheduledTaskRunsQuery>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str();

    // Existence check first so unknown parent ids surface 404, not
    // an empty list.
    match store(&state, &tenant_ctx).get_task(org_id, &id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    }

    // Parse the optional state filter.  An unknown tag surfaces as
    // 400 rather than "no results"; that mirrors how every other
    // enum-filtered endpoint in this surface behaves.
    let state_filter = match params.state.as_deref() {
        Some(s) => match RunState::from_db_str(s) {
            Some(rs) => Some(rs),
            None => return invalid_state(s),
        },
        None => None,
    };

    let limit = params.limit.unwrap_or(DEFAULT_RUNS_LIMIT).min(RUNS_LIMIT_CAP);

    match store(&state, &tenant_ctx)
        .list_runs_filtered(org_id, &id, params.since, state_filter, limit)
        .await
    {
        Ok(runs) => {
            #[derive(Serialize)]
            struct Body {
                items: Vec<ScheduledTaskRun>,
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(Body { items: runs }).unwrap()),
            )
                .into_response()
        }
        Err(e) => db_error(e),
    }
}

/// `GET /api/v1/scheduled-tasks/{id}/runs/{run_id}` -- fetch a single
/// run row.  Returns `404 Not Found` when either the parent task or
/// the run id is unknown (or belongs to a different tenant).
pub async fn get_scheduled_task_run(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((id, run_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str();

    // Parent existence: 404 on unknown id (or cross-tenant).
    match store(&state, &tenant_ctx).get_task(org_id, &id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    }

    match store(&state, &tenant_ctx).get_run(org_id, &run_id).await {
        Ok(Some(run)) => {
            // Guard against a run row that belongs to a different
            // task within the same tenant -- the store treats the
            // (org_id, run_id) pair as the lookup key, but the URL
            // promises the run belongs to `id`.  Mismatch ⇒ 404.
            if run.scheduled_task_id != id {
                return run_not_found(&run_id);
            }
            (StatusCode::OK, Json(serde_json::to_value(run).unwrap())).into_response()
        }
        Ok(None) => run_not_found(&run_id),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// Phase S.6: lifecycle controls (pause / resume / trigger + cancel)
// ---------------------------------------------------------------------

/// Fire the wake-up channel into the Runner so it re-polls
/// immediately instead of waiting out the natural poll interval.
/// `None` in unit-test contexts that don't exercise the scheduler
/// path; the wake-up step is silently skipped in that case.
fn wake_runner(state: &AppState) {
    if let Some(tx) = state.scheduled_tasks_wakeup_tx.as_ref() {
        let _ = tx.send(());
    }
}

/// Phase S.4 Wave B helper: emit a cross-host wakeup signal into the
/// `scheduled_tasks_wakeup_signals` table for a Runner on another
/// host to drain on its next poll iteration.  Logged + swallowed on
/// failure -- the in-process wake-up + the Runner's natural
/// `poll_interval` are both fallbacks.
async fn emit_db_wakeup(
    state: &AppState,
    tenant_ctx: &TenantContext,
    org_id: &str,
    scheduled_task_id: &str,
    kind: WakeupKind,
) {
    if let Err(e) = store(state, tenant_ctx)
        .emit_wakeup_signal(org_id, Some(scheduled_task_id), kind, Utc::now())
        .await
    {
        tracing::warn!(
            error = %e,
            task_id = %scheduled_task_id,
            kind = ?kind,
            "scheduled-tasks: emit_wakeup_signal failed; cross-host wakeup may be delayed"
        );
    }
}

/// `POST /api/v1/scheduled-tasks/{id}/pause` — flip the row to
/// `status = Paused`.
///
/// In-flight runs are NOT cancelled (per spec); the Runner's
/// `due_now` filter naturally hides paused rows so subsequent fires
/// are halted.  Idempotent: re-pausing an already-paused task is a
/// no-op that returns 200 with the unchanged row.
pub async fn pause_scheduled_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let mut task = match store(&state, &tenant_ctx).get_task(&org_id, &id).await {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    };
    if task.status == ScheduledTaskStatus::Completed {
        return completed_refusal(&task, "paused");
    }
    // Idempotent: already-paused is a no-op success.  We still send a
    // wake-up so a multi-host deployment observes the touch (cheap),
    // but skip the write to avoid churning updated_at.
    if matches!(task.status, ScheduledTaskStatus::Paused) {
        emit_db_wakeup(&state, &tenant_ctx, &org_id, &task.id, WakeupKind::Pause).await;
        wake_runner(&state);
        return (StatusCode::OK, Json(serde_json::to_value(&task).unwrap())).into_response();
    }
    task.status = ScheduledTaskStatus::Paused;
    // A paused task has no next fire; `resume` computes a fresh one.
    task.next_fire_at = None;
    task.updated_at = clock_now(&state);
    match store(&state, &tenant_ctx).update_task(&task).await {
        Ok(()) => {
            emit_db_wakeup(&state, &tenant_ctx, &org_id, &task.id, WakeupKind::Pause).await;
            wake_runner(&state);
            (StatusCode::OK, Json(serde_json::to_value(&task).unwrap())).into_response()
        }
        Err(e) => db_error(e),
    }
}

/// `POST /api/v1/scheduled-tasks/{id}/resume` — flip the row back to
/// `status = Enabled` and recompute `next_fire_at` from the current
/// clock.
///
/// Fires missed while paused are NOT replayed -- the spec is explicit
/// that catch-up applies only to host downtime via the misfire
/// policy.  Idempotent: resuming an already-enabled task is a no-op
/// that returns 200 with the unchanged row.
pub async fn resume_scheduled_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let mut task = match store(&state, &tenant_ctx).get_task(&org_id, &id).await {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    };
    if task.status == ScheduledTaskStatus::Completed {
        return completed_refusal(&task, "resumed");
    }
    // Idempotent: already-enabled is a no-op success.  See `pause`
    // above for the wake-up rationale.
    if matches!(task.status, ScheduledTaskStatus::Enabled) {
        emit_db_wakeup(&state, &tenant_ctx, &org_id, &task.id, WakeupKind::Resume).await;
        wake_runner(&state);
        return (StatusCode::OK, Json(serde_json::to_value(&task).unwrap())).into_response();
    }
    task.status = ScheduledTaskStatus::Enabled;
    task.paused_until = None;
    // Recompute next_fire_at from `now` so missed fires during the
    // pause window are dropped (per spec §"Lifecycle controls").  A
    // schedule that no longer has any valid future fire is allowed --
    // we just leave `next_fire_at = None` and the Runner naturally
    // skips the row.
    let now = clock_now(&state);
    task.next_fire_at = match computed_next_fire_at(&task, now) {
        Ok(next) => next,
        Err(error) => return schedule_error_response(error),
    };
    // A one-shot whose instant passed during the pause has no fire left (a
    // pause is not caught up): it is finished, not enabled with nothing to do.
    if task.next_fire_at.is_none() && matches!(task.schedule.trigger, ScheduleTrigger::At { .. }) {
        task.status = ScheduledTaskStatus::Completed;
    }
    task.updated_at = now;
    match store(&state, &tenant_ctx).update_task(&task).await {
        Ok(()) => {
            emit_db_wakeup(&state, &tenant_ctx, &org_id, &task.id, WakeupKind::Resume).await;
            wake_runner(&state);
            (StatusCode::OK, Json(serde_json::to_value(&task).unwrap())).into_response()
        }
        Err(e) => db_error(e),
    }
}

/// Body shape for `POST /api/v1/scheduled-tasks/{id}/trigger`.  Both
/// fields are optional; an empty body fires the stored task spec as
/// configured.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TriggerScheduledTaskRequest {
    /// Replaces `task_spec.task_payload_json.prompt` for this single
    /// dispatch.  The stored task spec is not mutated.
    #[serde(default)]
    pub override_prompt: Option<String>,
    /// Per-trigger label overrides; passed through to the dispatched
    /// task.  Round-tripped through the run row's extras for audit.
    #[serde(default)]
    pub labels: Vec<String>,
}

/// `POST /api/v1/scheduled-tasks/{id}/trigger` — fire the scheduled
/// task immediately.
///
/// Honors the configured [`ConcurrencyPolicy`]:
///
/// * `Allow`   — dispatch unconditionally; 200 + the new run row.
/// * `Forbid`  — when an in-flight run exists, record a Skipped
///   row with `skipped_reason = "ConcurrencyForbid"` and return
///   `409 Conflict` with the skipped row.
/// * `Replace` — when an in-flight run exists, flip every in-flight
///   run to `Replaced` (with `skipped_reason = "ConcurrencyReplace"`)
///   and dispatch the new fire; 200 + the new run row + a summary of
///   the replaced count.
///
/// When `override_prompt` or `labels` are supplied, a
/// `ScheduledTaskRunExtras` side-table row is inserted and the run
/// row's `metadata_json` is populated with
/// `{"override_prompt_id": "<extras_id>"}` so a reader can JOIN.
///
/// The handler does not call the `FireDispatcher` itself.  It inserts a
/// `Pending` run row at `fire_at = now`, pings the Runner's wake-up
/// channel, and the Runner's next iteration dispatches it
/// (`Runner::dispatch_pending_runs`) through the same code path used by
/// scheduled fires, applying the extras.  This keeps the trigger semantics identical to a
/// natural fire (concurrency-policy enforcement, misfire reconcile
/// interplay, multi-host claim dedup all live in the Runner).
pub async fn trigger_scheduled_task(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<TriggerScheduledTaskRequest>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let task = match store(&state, &tenant_ctx).get_task(&org_id, &id).await {
        Ok(Some(t)) => t,
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    };
    if task.status == ScheduledTaskStatus::Completed {
        return completed_refusal(&task, "triggered");
    }
    let now = clock_now(&state);

    // A practice-owned task fires, triggered or not, only while its owner is
    // effective (the fire-time check, as the Runner makes it), and that is
    // decided before the concurrency policy acts: a trigger of a retired
    // task, or one whose practice was just disabled, must not cancel the
    // in-flight run its `on_retire` may let finish. The trigger is recorded
    // as a `Skipped` run and answered like any trigger, with that run.
    if task.owner.is_some() {
        let skipped_reason = if task.retired_at.is_some() {
            Some("OwnerNotEffective")
        } else {
            match crate::practice_resources::owner_is_effective(&state, &task).await {
                Ok(true) => None,
                Ok(false) => Some("OwnerNotEffective"),
                Err(error) => {
                    tracing::warn!(task_id = %task.id, error = %format!("{error:#}"), "the owner fire-time check of a trigger failed; skipping it");
                    Some("OwnerCheckFailed")
                }
            }
        };
        if let Some(reason) = skipped_reason {
            let skipped = ScheduledTaskRun {
                id: uuid::Uuid::now_v7().to_string(),
                scheduled_task_id: task.id.clone(),
                org_id: org_id.clone(),
                fire_at: now,
                started_at: None,
                ended_at: Some(now),
                state: RunState::Skipped,
                target_session_id: None,
                target_task_id: None,
                error: None,
                skipped_reason: Some(reason.to_string()),
                failure_reason: None,
                metadata_json: Some(json!({ "trigger_origin": "rest" })),
                created_at: now,
            };
            if let Err(e) = store(&state, &tenant_ctx).create_run(&skipped).await {
                return db_error(e);
            }
            return (
                StatusCode::OK,
                Json(json!({ "run": serde_json::to_value(&skipped).unwrap() })),
            )
                .into_response();
        }
    }

    // Enforce the concurrency policy BEFORE allocating a fire claim.
    let mut replaced_run_ids: Vec<String> = Vec::new();
    match task.concurrency_policy {
        ConcurrencyPolicy::Allow => {}
        ConcurrencyPolicy::Forbid => {
            match store(&state, &tenant_ctx).has_in_flight_run(&org_id, &task.id).await {
                Ok(true) => {
                    // Record a Skipped row carrying the structured
                    // ConcurrencyForbid reason so the run history
                    // reflects the refused trigger.
                    let skipped = ScheduledTaskRun {
                        id: uuid::Uuid::now_v7().to_string(),
                        scheduled_task_id: task.id.clone(),
                        org_id: org_id.clone(),
                        fire_at: now,
                        started_at: None,
                        ended_at: Some(now),
                        state: RunState::Skipped,
                        target_session_id: None,
                        target_task_id: None,
                        error: None,
                        skipped_reason: Some("ConcurrencyForbid".to_string()),
                        failure_reason: None,
                        metadata_json: Some(json!({ "trigger_origin": "rest" })),
                        created_at: now,
                    };
                    if let Err(e) = store(&state, &tenant_ctx).create_run(&skipped).await {
                        // A DuplicateFire race (now == another fire's
                        // fire_at) is so unlikely we treat it as a
                        // generic store error.
                        return db_error(e);
                    }
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "concurrency_forbid",
                            "kind": "concurrency_forbid",
                            "detail": "Trigger refused: a previous run is still in flight under ConcurrencyPolicy::Forbid",
                            "run": serde_json::to_value(&skipped).unwrap(),
                        })),
                    )
                        .into_response();
                }
                Ok(false) => {}
                Err(e) => return db_error(e),
            }
        }
        ConcurrencyPolicy::Replace => {
            match store(&state, &tenant_ctx).list_in_flight_run_ids(&org_id, &task.id).await {
                Ok(in_flight) => {
                    for (old_run_id, target_task_id) in &in_flight {
                        // Flip the older in-flight run row to Replaced,
                        // then cancel its downstream task through the
                        // task-cancel route's body, as the Runner's own
                        // `Replace` does (a replaced run's task must stop:
                        // nothing else cancels it once the row is
                        // terminal).
                        if let Err(e) = store(&state, &tenant_ctx)
                            .mark_run_replaced(&org_id, old_run_id, now)
                            .await
                        {
                            return db_error(e);
                        }
                        if let Some(target_task_id) = target_task_id.as_deref() {
                            try_cancel_workspace_task(&state, &tenant_ctx, target_task_id).await;
                        }
                        replaced_run_ids.push(old_run_id.clone());
                    }
                }
                Err(e) => return db_error(e),
            }
        }
    }

    // Allocate the new run row (Pending, fire_at = now) and, when the
    // trigger carries an override prompt or labels, its extras row, and
    // insert them in one transaction: the Runner dispatches a Pending run
    // as soon as it sees it, so it must never see one whose extras are not
    // there yet (it would dispatch the stored prompt).
    let run_id = uuid::Uuid::now_v7().to_string();
    let extras = (payload.override_prompt.is_some() || !payload.labels.is_empty()).then(|| {
        ScheduledTaskRunExtras {
            id: uuid::Uuid::now_v7().to_string(),
            run_id: run_id.clone(),
            org_id: org_id.clone(),
            override_prompt: payload.override_prompt.clone(),
            labels: payload.labels.clone(),
            created_at: now,
        }
    });
    let metadata_json = Some(match &extras {
        Some(extras) => json!({
            "override_prompt_id": extras.id,
            "labels": extras.labels,
            "trigger_origin": "rest",
        }),
        None => json!({ "trigger_origin": "rest" }),
    });

    let new_run = ScheduledTaskRun {
        id: run_id.clone(),
        scheduled_task_id: task.id.clone(),
        org_id: org_id.clone(),
        fire_at: now,
        started_at: None,
        ended_at: None,
        state: RunState::Pending,
        target_session_id: None,
        target_task_id: None,
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json,
        created_at: now,
    };
    let inserted = match &extras {
        Some(extras) => store(&state, &tenant_ctx).create_run_with_extras(&new_run, extras).await,
        None => store(&state, &tenant_ctx).create_run(&new_run).await,
    };
    if let Err(e) = inserted {
        return db_error(e);
    }

    // Wake the Runner so the pending row is dispatched on the next
    // poll iteration (which observes the row + sees fire_at <= now).
    //
    // Phase S.4 Wave B: emit the DB-backed cross-host signal BEFORE
    // the in-process send so a Runner on a different host observes
    // the trigger via its next drain.
    emit_db_wakeup(&state, &tenant_ctx, &org_id, &task.id, WakeupKind::Trigger).await;
    wake_runner(&state);

    let body_run = new_run;

    let status = StatusCode::OK;
    let body = match task.concurrency_policy {
        ConcurrencyPolicy::Replace if !replaced_run_ids.is_empty() => json!({
            "run": serde_json::to_value(&body_run).unwrap(),
            "replaced_count": replaced_run_ids.len(),
            "replaced_run_ids": replaced_run_ids,
        }),
        _ => json!({
            "run": serde_json::to_value(&body_run).unwrap(),
        }),
    };
    (status, Json(body)).into_response()
}

/// `POST /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel` -- cancel
/// an in-flight scheduled-task run.
///
/// Flow:
///   1. Load the run (404 on unknown parent task or unknown run, or
///      cross-tenant).
///   2. Terminal runs are a no-op: returns 200 with the row unchanged.
///   3. If the run has `target_task_id` set, best-effort call the
///      regular task-cancel endpoint
///      (`DELETE /api/v1/tasks/{task_id}`).  A 404 from the task
///      surface is fine -- the downstream task already terminated.
///   4. Flip the run row to `Cancelled` with `ended_at = now`.
pub async fn cancel_scheduled_task_run(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((id, run_id)): Path<(String, String)>,
) -> impl IntoResponse {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    // Parent existence first.
    match store(&state, &tenant_ctx).get_task(&org_id, &id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found(&id),
        Err(e) => return db_error(e),
    }
    let run = match store(&state, &tenant_ctx).get_run(&org_id, &run_id).await {
        Ok(Some(r)) => {
            if r.scheduled_task_id != id {
                return run_not_found(&run_id);
            }
            r
        }
        Ok(None) => return run_not_found(&run_id),
        Err(e) => return db_error(e),
    };

    // Terminal → return the row unchanged.
    if run.state.is_terminal() {
        return (StatusCode::OK, Json(serde_json::to_value(&run).unwrap())).into_response();
    }

    // Best-effort cancel of the downstream task, in process through the
    // task-cancel route's body (`DELETE /api/v1/tasks/{id}`). A refusal
    // is logged but does NOT block the row flip -- the Cancelled state is
    // the authoritative signal for the operator.
    if let Some(target_task_id) = run.target_task_id.as_deref() {
        try_cancel_workspace_task(&state, &tenant_ctx, target_task_id).await;
    }

    let now = clock_now(&state);
    if let Err(e) = store(&state, &tenant_ctx)
        .update_run_state(&org_id, &run_id, RunState::Cancelled, Some(now), None)
        .await
    {
        return db_error(e);
    }
    // Reload so the response carries the latest row shape.
    match store(&state, &tenant_ctx).get_run(&org_id, &run_id).await {
        Ok(Some(r)) => (StatusCode::OK, Json(serde_json::to_value(&r).unwrap())).into_response(),
        Ok(None) => run_not_found(&run_id),
        Err(e) => db_error(e),
    }
}

/// Best-effort cancel of a run's downstream task, through the task-cancel
/// route's body in process (the same call the Runner's dispatcher makes for
/// `Replace` and `timeout_secs`). Used by [`cancel_scheduled_task_run`] when
/// the run has a `target_task_id`; a failure is logged and swallowed because
/// the run row's Cancelled state is the authoritative signal regardless of
/// the downstream task's answer.
pub(crate) async fn try_cancel_workspace_task(
    state: &AppState,
    tenant_ctx: &TenantContext,
    target_task_id: &str,
) {
    match crate::handlers::tasks::cancel_task_in_process(
        state.clone(),
        tenant_ctx.clone(),
        target_task_id.to_string(),
    )
    .await
    {
        Ok(response) => tracing::info!(
            target = %target_task_id,
            status = ?response.status,
            "scheduled-task run cancel: downstream task cancelled"
        ),
        Err(error) => tracing::warn!(
            target = %target_task_id,
            %error,
            "scheduled-task run cancel: the downstream task could not be cancelled"
        ),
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
    #[serial_test::parallel(env)]
    fn patch_request_distinguishes_omit_from_null_for_optional_optional() {
        // Absent fields → Option::None.
        let p: PatchScheduledTaskRequest = serde_json::from_value(json!({})).unwrap();
        assert!(p.description.is_none());
        assert!(p.paused_until.is_none());

        // Explicit null → Some(None) so the handler can clear the stored value.
        let p: PatchScheduledTaskRequest =
            serde_json::from_value(json!({ "description": null, "paused_until": null })).unwrap();
        assert_eq!(p.description, Some(None));
        assert_eq!(p.paused_until, Some(None));

        // Explicit value → Some(Some(value)).
        let p: PatchScheduledTaskRequest =
            serde_json::from_value(json!({ "description": "hello" })).unwrap();
        assert_eq!(p.description, Some(Some("hello".to_string())));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_request_defaults_for_omitted_fields() {
        // Minimal create body — no status, no concurrency_policy, no
        // misfire_policy, no history_retention.  Defaults kick in.
        let body = json!({
            "name": "daily-scan",
            "schedule": { "trigger": { "kind": "cron", "expression": "0 9 * * *" } },
            "target": {
                "kind": "task",
                "task_payload_json": { "prompt": "hello" }
            }
        });
        let p: CreateScheduledTaskRequest = serde_json::from_value(body).unwrap();
        assert_eq!(p.status, ScheduledTaskStatus::Enabled);
        assert_eq!(p.concurrency_policy, ConcurrencyPolicy::Allow);
        assert_eq!(p.misfire_policy, MisfirePolicy::RunOnce);
        assert_eq!(p.history_retention, HistoryRetention::default());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn create_request_rejects_unknown_enum_variant() {
        // Wrong trigger.kind tag → serde error.
        let body = json!({
            "name": "x",
            "schedule": { "trigger": { "kind": "not_a_real_kind", "expression": "0 * * * *" } },
            "target": { "kind": "task", "task_payload_json": {} }
        });
        let err = serde_json::from_value::<CreateScheduledTaskRequest>(body).unwrap_err();
        let s = err.to_string();
        assert!(
            s.contains("not_a_real_kind") || s.to_ascii_lowercase().contains("unknown variant"),
            "expected unknown-variant error, got: {s}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn duplicate_name_detector_matches_known_messages() {
        // Three forms the underlying drivers surface as a unique
        // violation.  The detector folds them all into 409.
        for msg in [
            "UNIQUE constraint failed: scheduled_tasks.org_id, scheduled_tasks.name",
            "duplicate key value violates unique constraint",
            "unique violation on (org_id, name)",
        ] {
            let err = ScheduledTasksDbError::Generic(msg.to_string());
            assert!(is_duplicate_name(&err), "should match: {msg}");
        }
        assert!(!is_duplicate_name(&ScheduledTasksDbError::Generic(
            "some other error".to_string()
        )));
    }
}
