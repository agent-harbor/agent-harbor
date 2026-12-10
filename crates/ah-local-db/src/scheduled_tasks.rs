// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Scheduled Tasks persistence (Milestone S.1).
//!
//! Backs the [Scheduled Tasks §"Database schema"] tables.  CRUD for the
//! two top-level resources the REST surface will expose in S.2:
//!
//! * `scheduled_tasks`     -- the canonical configuration record.
//! * `scheduled_task_runs` -- per-fire run-history rows.
//!
//! S.1 ships the schema + this store; S.2 ships REST CRUD on top
//! ([`crates/ah-rest-server/src/handlers/scheduled_tasks.rs`]).  The
//! schedule parser (S.3), runtime (S.4), and concurrency-policy
//! enforcement (S.5) layer atop this store using `due_now` +
//! `has_in_flight_run` + `create_run` + `update_run_state`.
//!
//! # Tenant scoping
//!
//! All public methods take an explicit `org_id: &str` so cross-
//! tenant operations cannot happen by mistake.  The pattern matches
//! [`crate::delegated_agents::DelegatedAgentsStore`] from Phase F.
//!
//! # Encoding
//!
//! Complex fields (`schedule`, `target`, `misfire_policy`,
//! `history_retention`) are stored as JSON text in the `_json`
//! columns.  Phase F established (and AMPA E.4 confirmed) that
//! postcard cannot round-trip serde adjacently-tagged enums without
//! an envelope, while JSON tolerates every shape and remains
//! dev-tool inspectable via `sqlite3`.
//!
//! Enum tag columns (`status`, `concurrency_policy`, `state`,
//! `last_run_state`) hold the JSON-serialized form of the Rust enum
//! variant (`"Enabled"`, `"Forbid"`, `"Pending"`, ...) so the wire
//! shape lines up with the REST surface.
//!
//! # Multi-host coordination
//!
//! The UNIQUE constraint on `(scheduled_task_id, fire_at)` in
//! `scheduled_task_runs` deduplicates fire claims across hosts: a
//! second host racing for the same fire observes the UNIQUE
//! constraint violation which surfaces here as
//! [`DbError::DuplicateFire`].  The scheduler runtime (S.4) treats
//! that variant as "already claimed by another host; skip".
//!
//! [Scheduled Tasks §"Database schema"]: ../../../../specs/Scheduled-Tasks.md

use ah_domain_types::practice_owner::{InstantiationScope, PracticeOwnerKey};
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, OnRetire, RunState, ScheduleSpec,
    ScheduleTrigger, ScheduledTask, ScheduledTaskOwner, ScheduledTaskRun, ScheduledTaskRunExtras,
    ScheduledTaskRunId, ScheduledTaskSpec, ScheduledTaskStatus,
};
use chrono::{DateTime, Utc};
use sqlx::{Any, AnyPool, Row};

use crate::dialect::{portable, portable_conn};

// ---------------------------------------------------------------------
// DbError
// ---------------------------------------------------------------------

/// Errors specific to the scheduled-tasks store.
///
/// The general DB error path goes through [`crate::Error`] like the
/// rest of the crate; [`DbError::DuplicateFire`] is split out because
/// the scheduler runtime (S.4) needs to recognize the
/// multi-host-coordination sentinel without parsing the lower-level
/// `sqlx::Error::Database` message.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// A second host attempted to claim the same `(scheduled_task_id,
    /// fire_at)` pair.  The UNIQUE constraint on
    /// `scheduled_task_runs` is the cross-host deduplication
    /// mechanism; the caller is expected to treat this as a soft skip
    /// rather than an error.
    #[error("fire already claimed: scheduled_task_id={scheduled_task_id} fire_at={fire_at}")]
    DuplicateFire {
        scheduled_task_id: String,
        fire_at: DateTime<Utc>,
    },

    /// Wraps any sqlx-level error (connection failure, malformed SQL,
    /// row decoding failure, ...).
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),

    /// Wraps JSON encode / decode failures on the complex columns.
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    /// Wraps anything that doesn't fit the other variants -- bad
    /// timestamp parsing, invalid enum tag in a row, org_id
    /// validation, etc.
    #[error("{0}")]
    Generic(String),
}

impl DbError {
    fn generic<S: Into<String>>(message: S) -> Self {
        Self::Generic(message.into())
    }
}

// ---------------------------------------------------------------------
// Wakeup signal queue (Phase S.4 follow-on Wave B: cross-host PATCH wakeup)
// ---------------------------------------------------------------------

/// Stable tag describing why a wakeup signal was emitted.
///
/// The Runner does not branch on the kind today (every observed signal
/// triggers the same re-poll + wake-then-relax behaviour) but the tag
/// is carried through to the row for debugging + future targeted
/// dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeupKind {
    /// A REST PATCH (or equivalent in-process write) touched the row.
    Patch,
    /// The row was paused.
    Pause,
    /// The row was resumed.
    Resume,
    /// The row was triggered (one-off immediate fire).
    Trigger,
}

impl WakeupKind {
    /// Stable string tag used in the DB column.  Kept lower-case to
    /// line up with the migration documentation.
    pub fn as_db_str(self) -> &'static str {
        match self {
            WakeupKind::Patch => "patch",
            WakeupKind::Pause => "pause",
            WakeupKind::Resume => "resume",
            WakeupKind::Trigger => "trigger",
        }
    }

    /// Parse a DB tag back into a [`WakeupKind`].  Returns `None` on an
    /// unrecognised tag; callers may treat that as a soft error and
    /// log the raw string.
    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "patch" => Some(WakeupKind::Patch),
            "pause" => Some(WakeupKind::Pause),
            "resume" => Some(WakeupKind::Resume),
            "trigger" => Some(WakeupKind::Trigger),
            _ => None,
        }
    }
}

/// A single row of the `scheduled_tasks_wakeup_signals` queue.
///
/// The Runner's drain helper marks each returned row's `consumed_at`
/// transactionally so a sibling Runner racing on the same row sees the
/// SELECT come up empty for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeupSignal {
    /// Auto-incrementing primary key.  Surfaced so tests can assert
    /// the drain returns the rows it claims to have consumed.
    pub id: i64,
    pub org_id: String,
    /// `None` for a global wakeup (e.g. resume reaper); the Runner
    /// re-polls the full due-now set in both cases today.
    pub scheduled_task_id: Option<String>,
    pub kind: WakeupKind,
    pub created_at: DateTime<Utc>,
    /// Set by the drain helper to the same `now` it consumed the row
    /// under.  `None` is impossible on a returned row (the helper only
    /// returns rows it has just marked consumed) but the field is
    /// `Option` so the same struct can be reused for read-only
    /// introspection.
    pub consumed_at: Option<DateTime<Utc>>,
}

// ---------------------------------------------------------------------
// InFlightRunWithTimeout (Phase S.8)
// ---------------------------------------------------------------------

/// A single in-flight run row joined with its parent task's
/// `timeout_secs` for the Phase S.8 Runner timeout watcher.
///
/// Only rows whose parent has a non-NULL `timeout_secs` appear in the
/// watcher's poll set so the join filter is server-side and the
/// watcher does not need a second per-row fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlightRunWithTimeout {
    pub org_id: String,
    pub run_id: String,
    /// The downstream workspace-task id, when the run has reached
    /// dispatch.  `None` for rows still in `Pending` claim state -- the
    /// watcher still flips them to `Failed(Timeout)` after the
    /// deadline elapses but does not call `dispatcher.cancel` with a
    /// missing id.
    pub target_task_id: Option<String>,
    /// Cursor used to compute the deadline:
    /// `started_at` when populated, otherwise the row's `fire_at`.
    pub started_at: DateTime<Utc>,
    /// Per-task timeout in seconds (server-side guarded non-NULL).
    pub timeout_secs: u32,
}

// ---------------------------------------------------------------------
// ScheduledTasksStore
// ---------------------------------------------------------------------

/// Database operations for `scheduled_tasks` + `scheduled_task_runs`.
///
/// Stateless: holds an [`AnyPool`] reference and runs each public
/// method as its own SQL operation.  Wrap in `Arc<>` when sharing
/// across tasks.
#[derive(Clone)]
pub struct ScheduledTasksStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    org_id: Option<String>,
}

impl<'a> ScheduledTasksStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
            org_id: None,
        }
    }

    /// Construct the HTTP request store fixed to the authenticated tenant.
    /// The scheduler runtime continues to use [`Self::new`] with its explicit
    /// worker database because it must poll across organizations.
    pub fn for_database(database: &'a crate::Database, tenant: &crate::TenantContext) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            org_id: Some(tenant.org_id().as_str().to_string()),
        }
    }

    async fn begin_tenant_operation(
        &self,
        org_id: &str,
    ) -> Result<sqlx::Transaction<'a, Any>, DbError> {
        validate_tenant_id(org_id)?;
        if self
            .org_id
            .as_deref()
            .is_some_and(|authenticated_org| authenticated_org != org_id)
        {
            return Err(DbError::generic(
                "scheduled-task org does not match authenticated tenant",
            ));
        }
        if let Some(database) = self.database {
            database.begin_tenant_tx(org_id).await.map_err(|error| match error {
                crate::Error::Database(error) => DbError::Sqlx(error),
                other => DbError::generic(other.to_string()),
            })
        } else {
            Ok(self.pool.begin().await?)
        }
    }

    fn require_worker_scope(&self, operation: &str) -> Result<(), DbError> {
        if self.database.is_some() {
            return Err(DbError::generic(format!(
                "cross-org scheduler operation {operation:?} is unavailable to request-scoped stores"
            )));
        }
        Ok(())
    }

    // -----------------------------------------------------------------
    // scheduled_tasks CRUD
    // -----------------------------------------------------------------

    /// Insert a fully-populated [`ScheduledTask`].  Caller supplies
    /// `id`, `created_at`, `updated_at`; the store does not derive
    /// them so callers in different contexts (REST handler, manager-
    /// agent tool, scheduler bootstrap) can stay symmetric.
    ///
    /// Returns [`DbError::Generic`] when `org_id` is empty (a
    /// guard against accidental cross-tenant inserts) or when the
    /// UNIQUE constraint on `(org_id, name)` is violated.
    pub async fn create_task(&self, task: &ScheduledTask) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(&task.org_id).await?;
        insert_task_on(tx.as_mut(), task, false).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Insert `task` unless a row with its `(org_id, name)` (or id) already
    /// exists; whether it was inserted. Reconciliation materializes an owned
    /// task through this: its reserved name is derived from its owner key, so
    /// of two servers materializing one key concurrently exactly one inserts
    /// and the other updates the row the first created.
    pub async fn insert_task_if_absent(&self, task: &ScheduledTask) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(&task.org_id).await?;
        let inserted = insert_task_on(tx.as_mut(), task, true).await?;
        tx.commit().await?;
        Ok(inserted)
    }

    /// The task named `name` in the tenant, whatever its status.
    pub async fn get_task_by_name(
        &self,
        org_id: &str,
        name: &str,
    ) -> Result<Option<ScheduledTask>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!("SELECT {TASK_COLUMNS} FROM scheduled_tasks WHERE org_id = ? AND name = ?"),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(name).fetch_optional(tx.as_mut()).await?;
        let task = row.map(|row| map_task_row(&row)).transpose()?;
        tx.commit().await?;
        Ok(task)
    }

    /// Every task of the tenant owned by a part of kind `part_kind`, retired
    /// or not: the owned rows reconciliation compares its desired set with.
    pub async fn list_owned_tasks(
        &self,
        org_id: &str,
        part_kind: &str,
    ) -> Result<Vec<ScheduledTask>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {TASK_COLUMNS} FROM scheduled_tasks \
                 WHERE org_id = ? AND owner_extension IS NOT NULL AND owner_part_kind = ? \
                 ORDER BY created_at ASC, id ASC"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(part_kind).fetch_all(tx.as_mut()).await?;
        let tasks = rows.iter().map(map_task_row).collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(tasks)
    }

    /// Write what reconciliation manages on an owned task: its description,
    /// schedule, target, concurrency policy, scope, owner facts and
    /// `next_fire_at`, and clear `retired_at` (a revival keeps the id and the
    /// run history). The run bookkeeping, `status` and `paused_until` (a
    /// user's pause) are left alone. Only an owned row with the same owner
    /// key is written; whether one was.
    pub async fn update_owned_task(&self, task: &ScheduledTask) -> Result<bool, DbError> {
        let owner = task
            .owner
            .as_ref()
            .ok_or_else(|| DbError::generic("update_owned_task needs an owned task"))?;
        let mut tx = self.begin_tenant_operation(&task.org_id).await?;
        let (_, _, _, _, owner_json) = owner_columns(Some(owner))?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_tasks
            SET description = ?, schedule_spec_json = ?, target_spec_json = ?,
                concurrency_policy = ?, workspace_uid = ?, repository_id = ?,
                owner_json = ?, next_fire_at = ?, retired_at = NULL, updated_at = ?
            WHERE id = ? AND org_id = ?
              AND owner_extension = ? AND owner_part_kind = ? AND owner_part_id = ?
              AND owner_scope = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(task.description.as_deref())
            .bind(serde_json::to_string(&task.schedule)?)
            .bind(serde_json::to_string(&task.target)?)
            .bind(task.concurrency_policy.as_db_str())
            .bind(task.workspace_uid.as_deref())
            .bind(task.repository_id)
            .bind(owner_json)
            .bind(task.next_fire_at.map(|t| t.to_rfc3339()))
            .bind(task.updated_at.to_rfc3339())
            .bind(&task.id)
            .bind(&task.org_id)
            .bind(&owner.key.extension)
            .bind(&owner.key.part_kind)
            .bind(&owner.key.part_id)
            .bind(owner.key.scope.canonical())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Record `owner`'s facts (its latest reconciliation error among them) on
    /// owned task `id` without touching anything else.
    pub async fn set_owner_facts(
        &self,
        org_id: &str,
        id: &str,
        owner: &ScheduledTaskOwner,
    ) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let (_, _, _, _, owner_json) = owner_columns(Some(owner))?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE scheduled_tasks SET owner_json = ? \
             WHERE id = ? AND org_id = ? AND owner_extension IS NOT NULL",
        );
        sqlx::query(&sql)
            .bind(owner_json)
            .bind(id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Retire owned task `id` at `at`: it stops firing (`next_fire_at`
    /// cleared) and keeps its run history. A task already retired keeps its
    /// first `retired_at`; whether this call retired it.
    pub async fn retire_task(
        &self,
        org_id: &str,
        id: &str,
        at: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE scheduled_tasks SET retired_at = ?, next_fire_at = NULL, updated_at = ? \
             WHERE id = ? AND org_id = ? AND owner_extension IS NOT NULL AND retired_at IS NULL",
        );
        let result = sqlx::query(&sql)
            .bind(at.to_rfc3339())
            .bind(at.to_rfc3339())
            .bind(id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Fetch a task by id within the given tenant.  Returns `None`
    /// when the row does not exist or belongs to a different tenant
    /// (the public API is "not found" either way so cross-tenant
    /// existence is not disclosed).  Soft-deleted (`Disabled`) rows
    /// are still returned by `get_task` -- the read path lets the
    /// caller inspect a disabled record.
    pub async fn get_task(&self, org_id: &str, id: &str) -> Result<Option<ScheduledTask>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(tx.as_mut(), SELECT_TASK_SQL);
        let row = sqlx::query(&sql).bind(id).bind(org_id).fetch_optional(tx.as_mut()).await?;
        let task = row.map(|row| map_task_row(&row)).transpose()?;
        tx.commit().await?;
        Ok(task)
    }

    /// List all tasks belonging to `org_id`.  When
    /// `include_disabled` is false (the default for the REST list
    /// handler) soft-deleted rows are hidden.
    pub async fn list_tasks(
        &self,
        org_id: &str,
        include_disabled: bool,
    ) -> Result<Vec<ScheduledTask>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = if include_disabled {
            r#"
            SELECT id, org_id, name, description, status, paused_until,
                   schedule_spec_json, target_spec_json,
                   concurrency_policy, misfire_policy_json, history_retention_json,
                   next_fire_at, last_fire_at, last_run_state,
                   consecutive_failure_count, timeout_secs, notify_on_failure,
                   created_at, updated_at,
                   workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
                   owner_scope, owner_json, retired_at
            FROM scheduled_tasks
            WHERE org_id = ?
            ORDER BY created_at ASC, id ASC
            "#
        } else {
            r#"
            SELECT id, org_id, name, description, status, paused_until,
                   schedule_spec_json, target_spec_json,
                   concurrency_policy, misfire_policy_json, history_retention_json,
                   next_fire_at, last_fire_at, last_run_state,
                   consecutive_failure_count, timeout_secs, notify_on_failure,
                   created_at, updated_at,
                   workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
                   owner_scope, owner_json, retired_at
            FROM scheduled_tasks
            WHERE org_id = ? AND status != 'Disabled'
            ORDER BY created_at ASC, id ASC
            "#
        };
        let sql = portable_conn(tx.as_mut(), sql);
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(tx.as_mut()).await?;
        let tasks = rows.iter().map(map_task_row).collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(tasks)
    }

    /// Overwrite an existing task row with the supplied shape.  The
    /// `updated_at` field is honored verbatim (the caller is
    /// responsible for refreshing it).  Uses the `(id, org_id)`
    /// pair as the WHERE clause so a cross-tenant write is a no-op.
    ///
    /// On a practice-owned row the fields reconciliation manages (its
    /// reserved name, schedule, target, concurrency policy and scope) are kept as
    /// stored whatever the shape carries, so an edit read before a
    /// reconciliation never writes stale managed values back; the owner
    /// columns and `retired_at` are written only by the owner operations.
    pub async fn update_task(&self, task: &ScheduledTask) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(&task.org_id).await?;
        let schedule_json = serde_json::to_string(&task.schedule)?;
        let target_json = serde_json::to_string(&task.target)?;
        let misfire_json = serde_json::to_string(&task.misfire_policy)?;
        let retention_json = serde_json::to_string(&task.history_retention)?;

        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_tasks
            SET name = CASE WHEN owner_extension IS NULL THEN ? ELSE name END,
                description = ?, status = ?, paused_until = ?,
                schedule_spec_json =
                    CASE WHEN owner_extension IS NULL THEN ? ELSE schedule_spec_json END,
                target_spec_json =
                    CASE WHEN owner_extension IS NULL THEN ? ELSE target_spec_json END,
                concurrency_policy =
                    CASE WHEN owner_extension IS NULL THEN ? ELSE concurrency_policy END,
                misfire_policy_json = ?, history_retention_json = ?,
                next_fire_at = ?, last_fire_at = ?, last_run_state = ?,
                consecutive_failure_count = ?, timeout_secs = ?, notify_on_failure = ?,
                updated_at = ?,
                workspace_uid = CASE WHEN owner_extension IS NULL THEN ? ELSE workspace_uid END,
                repository_id = CASE WHEN owner_extension IS NULL THEN ? ELSE repository_id END
            WHERE id = ? AND org_id = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(&task.name)
            .bind(task.description.as_deref())
            .bind(task.status.as_db_str())
            .bind(task.paused_until.map(|t| t.to_rfc3339()))
            .bind(schedule_json)
            .bind(target_json)
            .bind(task.concurrency_policy.as_db_str())
            .bind(misfire_json)
            .bind(retention_json)
            .bind(task.next_fire_at.map(|t| t.to_rfc3339()))
            .bind(task.last_fire_at.map(|t| t.to_rfc3339()))
            .bind(task.last_run_state.map(|s| s.as_db_str().to_string()))
            .bind(task.consecutive_failure_count as i64)
            .bind(task.timeout_secs.map(|v| v as i64))
            .bind(if task.notify_on_failure { 1_i64 } else { 0_i64 })
            .bind(task.updated_at.to_rfc3339())
            .bind(task.workspace_uid.as_deref())
            .bind(task.repository_id)
            .bind(&task.id)
            .bind(&task.org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::generic(format!(
                "scheduled task {id} not found in tenant",
                id = task.id
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Soft-delete: flip `status` to `Disabled` and refresh
    /// `updated_at`.  The row stays in the table so the run-history
    /// rows' FK target survives.  Returns an error when the row does
    /// not exist, belongs to a different tenant, or is owned by a
    /// practice (reconciliation retires an owned task; it is never
    /// deleted).
    pub async fn delete_task(&self, org_id: &str, id: &str) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let now = Utc::now();
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_tasks
            SET status = 'Disabled', updated_at = ?
            WHERE id = ? AND org_id = ? AND owner_extension IS NULL
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(now.to_rfc3339())
            .bind(id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::generic(format!(
                "scheduled task {id} not found in tenant, or owned by a practice (an owned \
                 task is retired by reconciliation, never deleted)"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    // -----------------------------------------------------------------
    // scheduled_task_runs CRUD
    // -----------------------------------------------------------------

    /// Insert a fully-populated [`ScheduledTaskRun`].
    ///
    /// Two hosts racing on the same `(scheduled_task_id, fire_at)`
    /// pair both reach this method; exactly one row lands and the
    /// other surfaces here as [`DbError::DuplicateFire`].  The
    /// scheduler runtime (S.4) treats that variant as "already
    /// claimed; skip" so the second host does not double-dispatch.
    pub async fn create_run(&self, run: &ScheduledTaskRun) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(&run.org_id).await?;
        insert_run_on(tx.as_mut(), run).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Insert a `trigger`'s run together with its extras row (override
    /// prompt, labels) in one transaction, so the runner never sees the run
    /// without the extras it points at (`metadata_json.override_prompt_id`)
    /// and dispatches the stored prompt instead.
    pub async fn create_run_with_extras(
        &self,
        run: &ScheduledTaskRun,
        extras: &ScheduledTaskRunExtras,
    ) -> Result<(), DbError> {
        if extras.run_id != run.id || extras.org_id != run.org_id {
            return Err(DbError::generic("run extras name another run"));
        }
        let mut tx = self.begin_tenant_operation(&run.org_id).await?;
        insert_run_on(tx.as_mut(), run).await?;
        insert_run_extras_on(tx.as_mut(), extras).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Fetch a run by id within the given tenant.  Returns `None`
    /// when the row does not exist or belongs to a different tenant.
    pub async fn get_run(
        &self,
        org_id: &str,
        id: &str,
    ) -> Result<Option<ScheduledTaskRun>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(tx.as_mut(), SELECT_RUN_SQL);
        let row = sqlx::query(&sql).bind(id).bind(org_id).fetch_optional(tx.as_mut()).await?;
        let run = row.map(|row| map_run_row(&row)).transpose()?;
        tx.commit().await?;
        Ok(run)
    }

    /// List the most recent runs for a scheduled task, newest first.
    /// `limit` is honored verbatim; the caller is responsible for
    /// clamping it to a sane range.
    pub async fn list_runs(
        &self,
        org_id: &str,
        scheduled_task_id: &str,
        limit: u32,
    ) -> Result<Vec<ScheduledTaskRun>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, scheduled_task_id, org_id, fire_at,
                   started_at, ended_at, state,
                   target_session_id, target_task_id,
                   error, skipped_reason, failure_reason, metadata_json, created_at
            FROM scheduled_task_runs
            WHERE org_id = ? AND scheduled_task_id = ?
            ORDER BY fire_at DESC, id DESC
            LIMIT ?
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(scheduled_task_id)
            .bind(limit as i64)
            .fetch_all(tx.as_mut())
            .await?;
        let runs = rows.iter().map(map_run_row).collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(runs)
    }

    /// Transition a run to a new state, recording `ended_at` and
    /// `error` when supplied.  Caller is responsible for enforcing
    /// the run-state machine (S.5 lands the explicit state-machine
    /// helper); the store just round-trips the values.
    pub async fn update_run_state(
        &self,
        org_id: &str,
        run_id: &str,
        new_state: RunState,
        ended_at: Option<DateTime<Utc>>,
        error: Option<String>,
    ) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET state = ?, ended_at = ?, error = ?
            WHERE id = ? AND org_id = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(new_state.as_db_str())
            .bind(ended_at.map(|t| t.to_rfc3339()))
            .bind(error.as_deref())
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::generic(format!(
                "scheduled task run {run_id} not found in tenant"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Phase S.8: variant of [`update_run_state`] that also records the
    /// structured `failure_reason` column.  Used by:
    ///
    /// * The Runner's dispatch-error path to record
    ///   `failure_reason = "NoMatchingExecutor"` when the underlying
    ///   dispatcher rejection carries that marker.
    /// * The Runner's timeout watcher to record
    ///   `failure_reason = "Timeout"` on runs that exceed their own
    ///   `timeout_secs`.
    ///
    /// Caller is responsible for passing a terminal `new_state`
    /// (typically [`RunState::Failed`]); the store does not enforce
    /// state-machine consistency here.
    pub async fn update_run_state_with_reason(
        &self,
        org_id: &str,
        run_id: &str,
        new_state: RunState,
        ended_at: Option<DateTime<Utc>>,
        error: Option<String>,
        failure_reason: Option<String>,
    ) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET state = ?, ended_at = ?, error = ?, failure_reason = ?
            WHERE id = ? AND org_id = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(new_state.as_db_str())
            .bind(ended_at.map(|t| t.to_rfc3339()))
            .bind(error.as_deref())
            .bind(failure_reason.as_deref())
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::generic(format!(
                "scheduled task run {run_id} not found in tenant"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Phase S.8 timeout watcher helper: list every in-flight
    /// (`Pending` / `Provisioning` / `Running`) run row across all
    /// tenants together with its parent's `timeout_secs` and the
    /// `started_at` cursor the watcher uses to compute the deadline.
    ///
    /// Returns `(org_id, run_id, target_task_id, started_at,
    /// timeout_secs)` tuples.  Rows whose parent task has
    /// `timeout_secs = NULL` are excluded server-side so the watcher
    /// only sees the rows it can act on.
    pub async fn list_in_flight_runs_with_timeout(
        &self,
    ) -> Result<Vec<InFlightRunWithTimeout>, DbError> {
        self.require_worker_scope("list_in_flight_runs_with_timeout")?;
        let sql = portable(
            self.pool,
            r#"
            SELECT r.org_id            AS org_id,
                   r.id                   AS run_id,
                   r.target_task_id       AS target_task_id,
                   r.started_at           AS started_at,
                   r.fire_at              AS fire_at,
                   t.timeout_secs         AS timeout_secs
            FROM scheduled_task_runs r
            JOIN scheduled_tasks t
                 ON t.id = r.scheduled_task_id AND t.org_id = r.org_id
            WHERE r.state IN ('Pending', 'Provisioning', 'Running')
              AND t.timeout_secs IS NOT NULL
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let org_id: String = row.try_get("org_id")?;
            let run_id: String = row.try_get("run_id")?;
            let target_task_id: Option<String> = row.try_get("target_task_id")?;
            let started_at_opt: Option<String> = row.try_get("started_at")?;
            let fire_at: String = row.try_get("fire_at")?;
            let timeout_secs_int: i64 = row.try_get("timeout_secs")?;
            out.push(InFlightRunWithTimeout {
                org_id,
                run_id,
                target_task_id,
                // Fall back to fire_at when started_at is NULL (run
                // claimed but not yet flipped to Running) so the
                // watcher still has a deadline cursor.
                started_at: opt_rfc3339(started_at_opt.as_deref())?
                    .unwrap_or(parse_rfc3339(&fire_at)?),
                timeout_secs: clamp_u32(timeout_secs_int, "timeout_secs")?,
            });
        }
        Ok(out)
    }

    /// Rows where `next_fire_at <= now` AND `status = Enabled` AND
    /// not paused (`paused_until IS NULL OR paused_until <= now`).
    /// Used by the scheduler runtime (S.4) to find tasks due for
    /// dispatch.  Tenant-agnostic: the runtime polls across all
    /// tenants in one shot.
    pub async fn due_now(&self, now: DateTime<Utc>) -> Result<Vec<ScheduledTask>, DbError> {
        self.require_worker_scope("due_now")?;
        let sql = portable(
            self.pool,
            r#"
            SELECT id, org_id, name, description, status, paused_until,
                   schedule_spec_json, target_spec_json,
                   concurrency_policy, misfire_policy_json, history_retention_json,
                   next_fire_at, last_fire_at, last_run_state,
                   consecutive_failure_count, timeout_secs, notify_on_failure,
                   created_at, updated_at,
                   workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
                   owner_scope, owner_json, retired_at
            FROM scheduled_tasks
            WHERE status = 'Enabled'
              AND retired_at IS NULL
              AND next_fire_at IS NOT NULL
              AND next_fire_at <= ?
              AND (paused_until IS NULL OR paused_until <= ?)
            ORDER BY next_fire_at ASC, id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(now.to_rfc3339())
            .bind(now.to_rfc3339())
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(map_task_row).collect()
    }

    /// True if any run for this task is in an in-flight state
    /// ([`RunState::Pending`], [`RunState::Provisioning`], or
    /// [`RunState::Running`]).  Used by
    /// [`ConcurrencyPolicy::Forbid`] / [`ConcurrencyPolicy::Replace`]
    /// enforcement (S.5).
    pub async fn has_in_flight_run(
        &self,
        org_id: &str,
        scheduled_task_id: &str,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT COUNT(*) AS cnt
            FROM scheduled_task_runs
            WHERE org_id = ? AND scheduled_task_id = ?
              AND state IN ('Pending', 'Provisioning', 'Running')
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(scheduled_task_id)
            .fetch_one(tx.as_mut())
            .await?;
        let cnt: i64 = row.try_get("cnt")?;
        tx.commit().await?;
        Ok(cnt > 0)
    }

    /// Return the ids + workspace-task ids of all in-flight runs for a
    /// scheduled task.  The workspace-task id is the
    /// [`ScheduledTaskRun::target_task_id`] populated by the
    /// [`crate::FireDispatcher`] when it forwards the fire to the
    /// regular `/api/v1/tasks` pipeline; for runs that haven't reached
    /// dispatch yet (state = `Pending`) it is `None`.
    ///
    /// Used by [`ConcurrencyPolicy::Replace`] enforcement (S.5) to
    /// flip the older rows to [`RunState::Replaced`] + ask the
    /// dispatcher to best-effort cancel the regular task.
    pub async fn list_in_flight_run_ids(
        &self,
        org_id: &str,
        scheduled_task_id: &str,
    ) -> Result<Vec<(ScheduledTaskRunId, Option<String>)>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, target_task_id
            FROM scheduled_task_runs
            WHERE org_id = ? AND scheduled_task_id = ?
              AND state IN ('Pending', 'Provisioning', 'Running')
            ORDER BY fire_at ASC, id ASC
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(scheduled_task_id)
            .fetch_all(tx.as_mut())
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id")?;
            let target_task_id: Option<String> = row.try_get("target_task_id")?;
            out.push((id, target_task_id));
        }
        tx.commit().await?;
        Ok(out)
    }

    /// List every task in the tenant that is currently `Enabled` (i.e.
    /// not `Paused` and not soft-deleted).  Used by the misfire
    /// reconciler on host startup (S.5).
    pub async fn list_enabled_tasks(&self, org_id: &str) -> Result<Vec<ScheduledTask>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, org_id, name, description, status, paused_until,
                   schedule_spec_json, target_spec_json,
                   concurrency_policy, misfire_policy_json, history_retention_json,
                   next_fire_at, last_fire_at, last_run_state,
                   consecutive_failure_count, timeout_secs, notify_on_failure,
                   created_at, updated_at,
                   workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
                   owner_scope, owner_json, retired_at
            FROM scheduled_tasks
            WHERE org_id = ? AND status = 'Enabled' AND retired_at IS NULL
            ORDER BY created_at ASC, id ASC
            "#,
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(tx.as_mut()).await?;
        let tasks = rows.iter().map(map_task_row).collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(tasks)
    }

    /// List `Enabled` tasks across all tenants.  Used by the misfire
    /// reconciler when the host runs a single Runner spanning every
    /// tenant (the default deployment shape).
    pub async fn list_all_enabled_tasks(&self) -> Result<Vec<ScheduledTask>, DbError> {
        self.require_worker_scope("list_all_enabled_tasks")?;
        let sql = portable(
            self.pool,
            r#"
            SELECT id, org_id, name, description, status, paused_until,
                   schedule_spec_json, target_spec_json,
                   concurrency_policy, misfire_policy_json, history_retention_json,
                   next_fire_at, last_fire_at, last_run_state,
                   consecutive_failure_count, timeout_secs, notify_on_failure,
                   created_at, updated_at,
                   workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
                   owner_scope, owner_json, retired_at
            FROM scheduled_tasks
            WHERE status = 'Enabled' AND retired_at IS NULL
            ORDER BY org_id ASC, created_at ASC, id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter().map(map_task_row).collect()
    }

    /// List runs for a scheduled task with the standard
    /// REST filters: `since` (created_at >= since), `state`
    /// (specific terminal/in-flight state), `limit`.  Used by the
    /// S.5 read-only run-history endpoints.
    pub async fn list_runs_filtered(
        &self,
        org_id: &str,
        scheduled_task_id: &str,
        since: Option<DateTime<Utc>>,
        state: Option<RunState>,
        limit: u32,
    ) -> Result<Vec<ScheduledTaskRun>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        // Compose the WHERE clause dynamically.  We use parameter
        // binding for everything user-provided.
        let mut sql = String::from(
            r#"
            SELECT id, scheduled_task_id, org_id, fire_at,
                   started_at, ended_at, state,
                   target_session_id, target_task_id,
                   error, skipped_reason, failure_reason, metadata_json, created_at
            FROM scheduled_task_runs
            WHERE org_id = ? AND scheduled_task_id = ?
            "#,
        );
        if since.is_some() {
            sql.push_str(" AND created_at >= ?");
        }
        if state.is_some() {
            sql.push_str(" AND state = ?");
        }
        sql.push_str("\n            ORDER BY fire_at DESC, id DESC\n            LIMIT ?");
        let sql = portable_conn(tx.as_mut(), &sql);
        let mut q = sqlx::query(&sql).bind(org_id).bind(scheduled_task_id);
        if let Some(s) = since {
            q = q.bind(s.to_rfc3339());
        }
        if let Some(st) = state {
            q = q.bind(st.as_db_str().to_string());
        }
        q = q.bind(limit as i64);
        let rows = q.fetch_all(tx.as_mut()).await?;
        let runs = rows.iter().map(map_run_row).collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(runs)
    }

    /// Delete a single run row by id (within tenant).  Used by the
    /// history-retention reaper (S.5).  Returns the number of rows
    /// actually removed (always `0` or `1`).
    pub async fn delete_run(&self, org_id: &str, run_id: &str) -> Result<u64, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            DELETE FROM scheduled_task_runs
            WHERE org_id = ? AND id = ?
            "#,
        );
        let result = sqlx::query(&sql).bind(org_id).bind(run_id).execute(tx.as_mut()).await?;
        let rows_affected = result.rows_affected();
        tx.commit().await?;
        Ok(rows_affected)
    }

    /// Flip a single in-flight run row to [`RunState::Replaced`] with
    /// the structured `skipped_reason = "ConcurrencyReplace"`.  Used
    /// by the S.6 trigger handler when the configured concurrency
    /// policy is `Replace` and an existing in-flight run must yield
    /// to the new fire.
    ///
    /// Mirrors the in-Runner `Runner::mark_replaced` helper but lives
    /// on the store so the REST handler can call it without taking a
    /// build-time dep on the runtime crate.
    pub async fn mark_run_replaced(
        &self,
        org_id: &str,
        run_id: &str,
        when: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET state = ?,
                ended_at = ?,
                skipped_reason = ?
            WHERE id = ? AND org_id = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(RunState::Replaced.as_db_str())
            .bind(when.to_rfc3339())
            .bind("ConcurrencyReplace")
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::generic(format!(
                "Replaced write missed run {run_id}"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Set the `metadata_json` column on a run row.  Used by the S.6
    /// trigger handler to back-patch the run row with the
    /// `override_prompt_id` pointer after the extras row has been
    /// inserted.
    pub async fn set_run_metadata(
        &self,
        org_id: &str,
        run_id: &str,
        metadata: &serde_json::Value,
    ) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let meta_str = serde_json::to_string(metadata)?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET metadata_json = ?
            WHERE id = ? AND org_id = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(meta_str)
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::generic(format!(
                "set_run_metadata missed run {run_id}"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    // -----------------------------------------------------------------
    // Run lifecycle after the claim (dispatch, completion)
    // -----------------------------------------------------------------

    /// Move a `Pending` run to `Running`, recording `started_at`, in one
    /// statement. Returns `false` when the run is no longer `Pending` (another
    /// runner claimed it, or it was replaced or cancelled first), in which
    /// case the caller must not dispatch it.
    ///
    /// This is the only way a run leaves `Pending`, so every dispatched run
    /// carries the instant its dispatch began (spec § "Run history"; issue
    /// `2026-10-11-a-scheduled-runs-started-at-is-never-saved`).
    pub async fn claim_pending_run(
        &self,
        org_id: &str,
        run_id: &str,
        started_at: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET state = 'Running', started_at = ?
            WHERE id = ? AND org_id = ? AND state = 'Pending'
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(started_at.to_rfc3339())
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Record what a dispatch produced on a `Running` run: the downstream
    /// task or session and the dispatch metadata. With `finished = Some(at)`
    /// the run also ends `Succeeded` at `at` (a target that is done once it is
    /// accepted); with `None` it stays `Running` until its downstream task
    /// ends ([`Self::finish_running_run`]).
    ///
    /// Only a `Running` run is written: a run that a `Replace` or the timeout
    /// watcher ended while its dispatch was in progress keeps that state.
    /// Returns whether the row was written.
    pub async fn record_run_dispatch(
        &self,
        org_id: &str,
        run_id: &str,
        target_session_id: Option<&str>,
        target_task_id: Option<&str>,
        metadata: Option<&serde_json::Value>,
        finished: Option<DateTime<Utc>>,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let metadata = metadata.map(serde_json::to_string).transpose()?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET state = ?, ended_at = ?,
                target_session_id = ?, target_task_id = ?, metadata_json = ?
            WHERE id = ? AND org_id = ? AND state = 'Running'
            "#,
        );
        let state = if finished.is_some() {
            RunState::Succeeded
        } else {
            RunState::Running
        };
        let result = sqlx::query(&sql)
            .bind(state.as_db_str())
            .bind(finished.map(|t| t.to_rfc3339()))
            .bind(target_session_id)
            .bind(target_task_id)
            .bind(metadata)
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// End a `Running` run in a terminal `state` at `ended_at`, with an
    /// optional `error` and structured `failure_reason`. Returns `false` when
    /// the run is not `Running` any more (a `Replace`, a cancel or the
    /// timeout watcher ended it first), so the first terminal state wins.
    pub async fn finish_running_run(
        &self,
        org_id: &str,
        run_id: &str,
        state: RunState,
        ended_at: DateTime<Utc>,
        error: Option<&str>,
        failure_reason: Option<&str>,
    ) -> Result<bool, DbError> {
        if !state.is_terminal() {
            return Err(DbError::generic(format!(
                "finish_running_run needs a terminal state, got {}",
                state.as_db_str()
            )));
        }
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET state = ?, ended_at = ?, error = ?, failure_reason = ?
            WHERE id = ? AND org_id = ? AND state = 'Running'
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(state.as_db_str())
            .bind(ended_at.to_rfc3339())
            .bind(error)
            .bind(failure_reason)
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// End a `Pending` run as `Skipped` with `skipped_reason` at `ended_at`
    /// (a claimed fire the runner will not dispatch). Returns `false` when
    /// the run is no longer `Pending`.
    pub async fn skip_pending_run(
        &self,
        org_id: &str,
        run_id: &str,
        skipped_reason: &str,
        ended_at: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_task_runs
            SET state = 'Skipped', skipped_reason = ?, ended_at = ?
            WHERE id = ? AND org_id = ? AND state = 'Pending'
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(skipped_reason)
            .bind(ended_at.to_rfc3339())
            .bind(run_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Every `Pending` run, across tenants, whose `fire_at` is at or before
    /// `now`, oldest first: the runs the runner still has to dispatch (a REST
    /// `trigger` inserts one; a runner that stopped between its claim and its
    /// dispatch leaves one).
    pub async fn list_due_pending_runs(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<ScheduledTaskRun>, DbError> {
        self.require_worker_scope("list_due_pending_runs")?;
        let sql = portable(
            self.pool,
            r#"
            SELECT id, scheduled_task_id, org_id, fire_at,
                   started_at, ended_at, state,
                   target_session_id, target_task_id,
                   error, skipped_reason, failure_reason, metadata_json, created_at
            FROM scheduled_task_runs
            WHERE state = 'Pending' AND fire_at <= ?
            ORDER BY fire_at ASC, id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(now.to_rfc3339()).fetch_all(self.pool).await?;
        rows.iter().map(map_run_row).collect()
    }

    /// Every `Running` run, across tenants, that started a downstream task:
    /// the runs whose outcome is the outcome of that task.
    pub async fn list_running_task_runs(&self) -> Result<Vec<ScheduledTaskRun>, DbError> {
        self.require_worker_scope("list_running_task_runs")?;
        let sql = portable(
            self.pool,
            r#"
            SELECT id, scheduled_task_id, org_id, fire_at,
                   started_at, ended_at, state,
                   target_session_id, target_task_id,
                   error, skipped_reason, failure_reason, metadata_json, created_at
            FROM scheduled_task_runs
            WHERE state = 'Running' AND target_task_id IS NOT NULL
            ORDER BY fire_at ASC, id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter().map(map_run_row).collect()
    }

    /// Record a fire on its task: `last_fire_at`, `last_run_state` and, with
    /// `next_fire_at = Some(next)`, the recomputed `next_fire_at` (`None`
    /// leaves it, as a `trigger` fire must). Only these columns are written,
    /// so an edit that lands while the fire is dispatched (a pause, a
    /// `PATCH`) is not overwritten; `next_fire_at` is written only while the
    /// stored schedule is still `task`'s and the task is `Enabled`, since a
    /// schedule edit or a pause computes its own.
    pub async fn record_fire(
        &self,
        task: &ScheduledTask,
        last_fire_at: DateTime<Utc>,
        last_run_state: RunState,
        next_fire_at: Option<Option<DateTime<Utc>>>,
        now: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let (org_id, task_id) = (task.org_id.as_str(), task.id.as_str());
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let schedule_json = serde_json::to_string(&task.schedule)?;
        let (advance, next_fire_at) = match next_fire_at {
            Some(next) => (1_i64, next),
            None => (0_i64, None),
        };
        // A one-shot (`at`) whose instant was handled has no next fire and is
        // finished: `Completed`, under the same guard as the advance (an edit
        // or a pause that landed during the dispatch decides for itself).
        let completes = i64::from(
            advance == 1
                && next_fire_at.is_none()
                && matches!(task.schedule.trigger, ScheduleTrigger::At { .. }),
        );
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_tasks
            SET last_fire_at = ?, last_run_state = ?,
                next_fire_at = CASE
                    WHEN ? = 1 AND schedule_spec_json = ? AND status = 'Enabled'
                         AND retired_at IS NULL THEN ?
                    ELSE next_fire_at
                END,
                status = CASE
                    WHEN ? = 1 AND schedule_spec_json = ? AND status = 'Enabled'
                         AND retired_at IS NULL THEN 'Completed'
                    ELSE status
                END,
                updated_at = ?
            WHERE id = ? AND org_id = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(last_fire_at.to_rfc3339())
            .bind(last_run_state.as_db_str())
            .bind(advance)
            .bind(schedule_json.clone())
            .bind(next_fire_at.map(|t| t.to_rfc3339()))
            .bind(completes)
            .bind(schedule_json)
            .bind(now.to_rfc3339())
            .bind(task_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(DbError::generic(format!(
                "scheduled task {task_id} not found in tenant"
            )));
        }
        tx.commit().await?;
        Ok(())
    }

    /// Set a task's `last_run_state` to `state` when its last fire is
    /// `fire_at` (a run that ends after a newer fire leaves the newer state).
    pub async fn set_last_run_state(
        &self,
        org_id: &str,
        task_id: &str,
        fire_at: DateTime<Utc>,
        state: RunState,
    ) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_tasks
            SET last_run_state = ?
            WHERE id = ? AND org_id = ? AND last_fire_at = ?
            "#,
        );
        sqlx::query(&sql)
            .bind(state.as_db_str())
            .bind(task_id)
            .bind(org_id)
            .bind(fire_at.to_rfc3339())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Every task, across tenants, held by a `paused_until` at or before
    /// `now`: `Paused` ones the scheduler resumes at that instant, and
    /// `Enabled` ones whose hold has ended (issue
    /// `2026-10-11-a-paused-scheduled-task-never-resumes-at-paused-until`).
    pub async fn list_tasks_due_to_resume(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<ScheduledTask>, DbError> {
        self.require_worker_scope("list_tasks_due_to_resume")?;
        let sql = portable(
            self.pool,
            r#"
            SELECT id, org_id, name, description, status, paused_until,
                   schedule_spec_json, target_spec_json,
                   concurrency_policy, misfire_policy_json, history_retention_json,
                   next_fire_at, last_fire_at, last_run_state,
                   consecutive_failure_count, timeout_secs, notify_on_failure,
                   created_at, updated_at,
                   workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
                   owner_scope, owner_json, retired_at
            FROM scheduled_tasks
            WHERE status IN ('Paused', 'Enabled')
              AND retired_at IS NULL
              AND paused_until IS NOT NULL
              AND paused_until <= ?
            ORDER BY paused_until ASC, id ASC
            "#,
        )
        .await?;
        let rows = sqlx::query(&sql).bind(now.to_rfc3339()).fetch_all(self.pool).await?;
        rows.iter().map(map_task_row).collect()
    }

    /// Resume a task whose hold has ended: `status = Enabled`, `paused_until`
    /// cleared, `next_fire_at` set to `next_fire_at` — exactly what `resume`
    /// writes. Only written while the row still carries `paused_until` (and
    /// is not soft-deleted), so a concurrent edit or a second runner does not
    /// resume it twice. Returns whether it was resumed.
    pub async fn resume_held_task(
        &self,
        org_id: &str,
        task_id: &str,
        paused_until: DateTime<Utc>,
        next_fire_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_tasks
            SET status = 'Enabled', paused_until = NULL, next_fire_at = ?, updated_at = ?
            WHERE id = ? AND org_id = ? AND paused_until = ?
              AND status IN ('Paused', 'Enabled')
              AND retired_at IS NULL
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(next_fire_at.map(|t| t.to_rfc3339()))
            .bind(now.to_rfc3339())
            .bind(task_id)
            .bind(org_id)
            .bind(paused_until.to_rfc3339())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Finish a one-shot (`at`) task whose instant passed while it was held:
    /// `status = Completed`, no next fire. Only an `Enabled` row with no next
    /// fire is written, so a concurrent edit that re-armed it stands.
    pub async fn complete_one_shot(
        &self,
        org_id: &str,
        task_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE scheduled_tasks SET status = 'Completed', next_fire_at = NULL, updated_at = ? \
             WHERE id = ? AND org_id = ? AND status = 'Enabled' AND next_fire_at IS NULL",
        );
        let result = sqlx::query(&sql)
            .bind(now.to_rfc3339())
            .bind(task_id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// Give an `Enabled` task stored with no `next_fire_at` the one computed
    /// for it: the Runner's start-up repair of rows written by builds that
    /// stored none (issue
    /// `2026-11-08-scheduled-tasks-created-before-the-next-fire-fix-never-fire-after-an-upgrade`;
    /// `specs/Scheduled-Tasks.md` § "Scheduled tasks (CRUD)").
    ///
    /// Only `next_fire_at` and `updated_at` are written, and only while the
    /// row is still `Enabled`, not retired, has no `next_fire_at` and keeps
    /// `task`'s schedule (the one `next_fire_at` was computed from). A
    /// concurrent `PATCH`, pause or retirement from another host therefore
    /// stands, and a second Runner's pass is a no-op. Returns whether the row
    /// was written.
    pub async fn set_missing_next_fire_at(
        &self,
        task: &ScheduledTask,
        next_fire_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<bool, DbError> {
        let mut tx = self.begin_tenant_operation(&task.org_id).await?;
        let schedule_json = serde_json::to_string(&task.schedule)?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE scheduled_tasks
            SET next_fire_at = ?, updated_at = ?
            WHERE id = ? AND org_id = ?
              AND status = 'Enabled'
              AND retired_at IS NULL
              AND next_fire_at IS NULL
              AND schedule_spec_json = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(next_fire_at.to_rfc3339())
            .bind(now.to_rfc3339())
            .bind(&task.id)
            .bind(&task.org_id)
            .bind(schedule_json)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    /// The earliest `paused_until` after `now` among held tasks (`Paused` or
    /// `Enabled`), across tenants: the runner wakes for it.
    pub async fn earliest_hold_end(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<DateTime<Utc>>, DbError> {
        self.require_worker_scope("earliest_hold_end")?;
        let sql = portable(
            self.pool,
            r#"
            SELECT MIN(paused_until) AS earliest
            FROM scheduled_tasks
            WHERE status IN ('Paused', 'Enabled')
              AND retired_at IS NULL
              AND paused_until IS NOT NULL
              AND paused_until > ?
            "#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(now.to_rfc3339()).fetch_one(self.pool).await?;
        let earliest: Option<String> = row.try_get("earliest")?;
        opt_rfc3339(earliest.as_deref())
    }

    /// The organizations that own at least one scheduled task: the tenants
    /// the history reaper walks.
    pub async fn list_task_org_ids(&self) -> Result<Vec<String>, DbError> {
        self.require_worker_scope("list_task_org_ids")?;
        let sql = portable(
            self.pool,
            "SELECT DISTINCT CAST(org_id AS TEXT) AS org_id FROM scheduled_tasks ORDER BY 1",
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("org_id").map_err(DbError::from))
            .collect()
    }

    // -----------------------------------------------------------------
    // scheduled_task_run_extras (Phase S.6)
    // -----------------------------------------------------------------

    /// Insert a [`ScheduledTaskRunExtras`] side-table row carrying the
    /// one-off override prompt + label overrides supplied by the
    /// S.6 trigger endpoint.  Caller supplies `id`, `created_at`;
    /// the store does not derive them.
    ///
    /// The matching run row records a `{"override_prompt_id": "..."}`
    /// pointer in its `metadata_json` so a reader can JOIN here.
    pub async fn create_run_extras(&self, extras: &ScheduledTaskRunExtras) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(&extras.org_id).await?;
        insert_run_extras_on(tx.as_mut(), extras).await?;
        tx.commit().await?;
        Ok(())
    }

    // -----------------------------------------------------------------
    // scheduled_tasks_wakeup_signals queue (Phase S.4 Wave B)
    // -----------------------------------------------------------------

    /// Insert a new row into `scheduled_tasks_wakeup_signals`.
    ///
    /// Called by the REST surface (PATCH / pause / resume / trigger)
    /// after a successful CRUD/lifecycle write so a Runner running on
    /// a different host observes the touch within
    /// `wakeup_burst_interval` rather than the natural `poll_interval`.
    ///
    /// `org_id` must be non-empty.  `scheduled_task_id` is optional:
    /// `None` means a global wakeup (the spec section on multi-host
    /// coordination calls this out for the resume-reaper case); the
    /// Runner treats both shapes identically today.
    pub async fn emit_wakeup_signal(
        &self,
        org_id: &str,
        scheduled_task_id: Option<&str>,
        kind: WakeupKind,
        now: DateTime<Utc>,
    ) -> Result<(), DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let org_id_expression = if crate::db_time::conn_is_postgres(tx.as_mut()) {
            "CAST(? AS UUID)"
        } else {
            "?"
        };
        let template = format!(
            r#"
            INSERT INTO scheduled_tasks_wakeup_signals
                (org_id, scheduled_task_id, kind, created_at, consumed_at)
            VALUES ({org_id_expression}, ?, ?, ?, NULL)
            "#,
        );
        let sql = portable_conn(tx.as_mut(), &template);
        sqlx::query(&sql)
            .bind(org_id)
            .bind(scheduled_task_id)
            .bind(kind.as_db_str())
            .bind(now.to_rfc3339())
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Atomically claim + return the unconsumed wakeup signals for
    /// `org_id`.
    ///
    /// The implementation wraps a SELECT + UPDATE in a single
    /// transaction so two Runners racing on the same tenant cannot
    /// both observe the same row -- the first commits its update,
    /// the second sees zero matching rows.
    ///
    /// `limit` caps how many rows are returned per call (Wave B sets
    /// it to 100 internally to keep the UPDATE statement bounded; the
    /// Runner polls again on the next iteration if more remain).
    /// `now` is the timestamp written into the `consumed_at` column on
    /// every returned row.
    pub async fn drain_wakeup_signals(
        &self,
        org_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<WakeupSignal>, DbError> {
        self.drain_wakeup_signals_with_limit(org_id, now, 100).await
    }

    /// Variant of [`drain_wakeup_signals`] that takes an explicit
    /// `limit`.  Exposed primarily for tests; production callers use
    /// the default-100 helper.
    pub async fn drain_wakeup_signals_with_limit(
        &self,
        org_id: &str,
        now: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<WakeupSignal>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        // 1. Select the unconsumed rows in FIFO order.  The partial
        //    index `ix_st_wakeup_unconsumed` backs this query.
        let select_sql = portable_conn(
            &mut tx,
            r#"
            SELECT id, org_id, scheduled_task_id, kind, created_at
            FROM scheduled_tasks_wakeup_signals
            WHERE org_id = ? AND consumed_at IS NULL
            ORDER BY created_at ASC, id ASC
            LIMIT ?
            "#,
        );
        let rows = sqlx::query(&select_sql)
            .bind(org_id)
            .bind(limit as i64)
            .fetch_all(&mut *tx)
            .await?;
        if rows.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        let mut out: Vec<WakeupSignal> = Vec::with_capacity(rows.len());
        let consumed_at_str = now.to_rfc3339();
        for row in &rows {
            let id: i64 = row.try_get("id")?;
            let tenant_id_col: String = row.try_get("org_id")?;
            let scheduled_task_id: Option<String> = row.try_get("scheduled_task_id")?;
            let kind_str: String = row.try_get("kind")?;
            let created_at_str: String = row.try_get("created_at")?;
            let kind = WakeupKind::from_db_str(&kind_str).ok_or_else(|| {
                DbError::generic(format!("invalid wakeup-signal kind in DB: {kind_str:?}"))
            })?;
            out.push(WakeupSignal {
                id,
                org_id: tenant_id_col,
                scheduled_task_id,
                kind,
                created_at: parse_rfc3339(&created_at_str)?,
                consumed_at: Some(now),
            });
        }
        // 2. Mark every claimed row consumed in the same transaction.
        //    The UPDATE keys on `id` (an INTEGER PK) so it is constant-
        //    time per row.  We issue one UPDATE per row to keep the SQL
        //    portable across SQLite and Postgres (neither has a single
        //    cross-backend "UPDATE ... WHERE id IN (...)" with a
        //    statically known list of ids that we can `bind`).
        let consume_sql = portable_conn(
            &mut tx,
            r#"
                UPDATE scheduled_tasks_wakeup_signals
                SET consumed_at = ?
                WHERE id = ? AND consumed_at IS NULL
                "#,
        );
        for sig in &out {
            let res = sqlx::query(&consume_sql)
                .bind(&consumed_at_str)
                .bind(sig.id)
                .execute(&mut *tx)
                .await?;
            if res.rows_affected() == 0 {
                // Another transaction beat us to this row.  Drop it
                // from the return set so the caller only sees rows it
                // exclusively owns.
                tx.rollback().await?;
                return Err(DbError::generic(
                    "drain_wakeup_signals: lost row consumption race; retrying on next poll",
                ));
            }
        }
        tx.commit().await?;
        Ok(out)
    }

    /// Cross-tenant variant of [`drain_wakeup_signals`] for the
    /// production Runner which polls every tenant in one pass (its
    /// `due_now` query is already tenant-agnostic).
    ///
    /// The transaction guarantees are identical to the tenant-scoped
    /// version: a SELECT + per-row UPDATE under one transaction, so a
    /// sibling Runner racing on the same row sees zero rows.
    pub async fn drain_all_wakeup_signals(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<WakeupSignal>, DbError> {
        self.require_worker_scope("drain_all_wakeup_signals")?;
        self.drain_all_wakeup_signals_with_limit(now, 100).await
    }

    /// Variant of [`drain_all_wakeup_signals`] with an explicit
    /// `limit`.  Exposed for tests; production uses the default-100
    /// helper above.
    pub async fn drain_all_wakeup_signals_with_limit(
        &self,
        now: DateTime<Utc>,
        limit: u32,
    ) -> Result<Vec<WakeupSignal>, DbError> {
        self.require_worker_scope("drain_all_wakeup_signals_with_limit")?;
        let mut tx = self.pool.begin().await?;
        let select_sql = portable_conn(
            &mut tx,
            r#"
            SELECT id, org_id, scheduled_task_id, kind, created_at
            FROM scheduled_tasks_wakeup_signals
            WHERE consumed_at IS NULL
            ORDER BY created_at ASC, id ASC
            LIMIT ?
            "#,
        );
        let rows = sqlx::query(&select_sql).bind(limit as i64).fetch_all(&mut *tx).await?;
        if rows.is_empty() {
            tx.commit().await?;
            return Ok(Vec::new());
        }
        let mut out: Vec<WakeupSignal> = Vec::with_capacity(rows.len());
        let consumed_at_str = now.to_rfc3339();
        for row in &rows {
            let id: i64 = row.try_get("id")?;
            let tenant_id_col: String = row.try_get("org_id")?;
            let scheduled_task_id: Option<String> = row.try_get("scheduled_task_id")?;
            let kind_str: String = row.try_get("kind")?;
            let created_at_str: String = row.try_get("created_at")?;
            let kind = WakeupKind::from_db_str(&kind_str).ok_or_else(|| {
                DbError::generic(format!("invalid wakeup-signal kind in DB: {kind_str:?}"))
            })?;
            out.push(WakeupSignal {
                id,
                org_id: tenant_id_col,
                scheduled_task_id,
                kind,
                created_at: parse_rfc3339(&created_at_str)?,
                consumed_at: Some(now),
            });
        }
        let consume_sql = portable_conn(
            &mut tx,
            r#"
                UPDATE scheduled_tasks_wakeup_signals
                SET consumed_at = ?
                WHERE id = ? AND consumed_at IS NULL
                "#,
        );
        for sig in &out {
            let res = sqlx::query(&consume_sql)
                .bind(&consumed_at_str)
                .bind(sig.id)
                .execute(&mut *tx)
                .await?;
            if res.rows_affected() == 0 {
                tx.rollback().await?;
                return Err(DbError::generic(
                    "drain_all_wakeup_signals: lost row consumption race; retrying on next poll",
                ));
            }
        }
        tx.commit().await?;
        Ok(out)
    }

    /// Delete consumed wakeup-signal rows whose `consumed_at` predates
    /// `older_than`.  Used by the Runner's periodic reaper to keep the
    /// table bounded.
    ///
    /// Returns the number of rows actually removed.  Rows whose
    /// `consumed_at` is NULL (unconsumed) are NEVER pruned regardless
    /// of age.
    pub async fn prune_consumed_wakeup_signals(
        &self,
        older_than: DateTime<Utc>,
    ) -> Result<u64, DbError> {
        self.require_worker_scope("prune_consumed_wakeup_signals")?;
        let sql = portable(
            self.pool,
            r#"
            DELETE FROM scheduled_tasks_wakeup_signals
            WHERE consumed_at IS NOT NULL
              AND consumed_at < ?
            "#,
        )
        .await?;
        let result = sqlx::query(&sql).bind(older_than.to_rfc3339()).execute(self.pool).await?;
        Ok(result.rows_affected())
    }

    /// Count the unconsumed wakeup-signal rows for a tenant.  Test +
    /// observability helper -- the Runner does not use it on the hot
    /// path (it drains the rows directly).
    pub async fn count_unconsumed_wakeup_signals(&self, org_id: &str) -> Result<u64, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT COUNT(*) AS cnt
            FROM scheduled_tasks_wakeup_signals
            WHERE org_id = ? AND consumed_at IS NULL
            "#,
        );
        let row = sqlx::query(&sql).bind(org_id).fetch_one(tx.as_mut()).await?;
        let cnt: i64 = row.try_get("cnt")?;
        tx.commit().await?;
        Ok(cnt as u64)
    }

    /// Count the consumed (but not yet reaped) wakeup-signal rows for a
    /// tenant.  Test helper.
    pub async fn count_consumed_wakeup_signals(&self, org_id: &str) -> Result<u64, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT COUNT(*) AS cnt
            FROM scheduled_tasks_wakeup_signals
            WHERE org_id = ? AND consumed_at IS NOT NULL
            "#,
        );
        let row = sqlx::query(&sql).bind(org_id).fetch_one(tx.as_mut()).await?;
        let cnt: i64 = row.try_get("cnt")?;
        tx.commit().await?;
        Ok(cnt as u64)
    }

    /// Fetch the extras row for a given `run_id` within `org_id`.
    /// Returns `None` when no extras row exists (the typical case for
    /// scheduler-originated fires) or when the row belongs to a
    /// different tenant.
    pub async fn get_run_extras(
        &self,
        org_id: &str,
        run_id: &str,
    ) -> Result<Option<ScheduledTaskRunExtras>, DbError> {
        let mut tx = self.begin_tenant_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, run_id, org_id, override_prompt, labels_json, created_at
            FROM scheduled_task_run_extras
            WHERE run_id = ? AND org_id = ?
            "#,
        );
        let row = sqlx::query(&sql).bind(run_id).bind(org_id).fetch_optional(tx.as_mut()).await?;
        let extras = row.map(|row| map_run_extras_row(&row)).transpose()?;
        tx.commit().await?;
        Ok(extras)
    }
}

/// Insert `run` on `conn` (see [`ScheduledTasksStore::create_run`]).
async fn insert_run_on(
    conn: &mut sqlx::AnyConnection,
    run: &ScheduledTaskRun,
) -> Result<(), DbError> {
    let metadata_json = match &run.metadata_json {
        Some(v) => Some(serde_json::to_string(v)?),
        None => None,
    };
    let org_id_expression = if crate::db_time::conn_is_postgres(conn) {
        "CAST(? AS UUID)"
    } else {
        "?"
    };
    let template = format!(
        r#"
        INSERT INTO scheduled_task_runs (
            id, scheduled_task_id, org_id, fire_at,
            started_at, ended_at, state,
            target_session_id, target_task_id,
            error, skipped_reason, failure_reason, metadata_json, created_at
        ) VALUES (
            ?, ?, {org_id_expression}, ?,
            ?, ?, ?,
            ?, ?,
            ?, ?, ?, ?, ?
        )
        "#,
    );
    let sql = portable_conn(conn, &template);
    let result = sqlx::query(&sql)
        .bind(&run.id)
        .bind(&run.scheduled_task_id)
        .bind(&run.org_id)
        .bind(run.fire_at.to_rfc3339())
        .bind(run.started_at.map(|t| t.to_rfc3339()))
        .bind(run.ended_at.map(|t| t.to_rfc3339()))
        .bind(run.state.as_db_str())
        .bind(run.target_session_id.as_deref())
        .bind(run.target_task_id.as_deref())
        .bind(run.error.as_deref())
        .bind(run.skipped_reason.as_deref())
        .bind(run.failure_reason.as_deref())
        .bind(metadata_json)
        .bind(run.created_at.to_rfc3339())
        .execute(conn)
        .await;
    match result {
        Ok(_) => Ok(()),
        Err(e) if is_unique_violation(&e) => Err(DbError::DuplicateFire {
            scheduled_task_id: run.scheduled_task_id.clone(),
            fire_at: run.fire_at,
        }),
        Err(e) => Err(DbError::Sqlx(e)),
    }
}

/// Insert `extras` on `conn` (see [`ScheduledTasksStore::create_run_extras`]).
async fn insert_run_extras_on(
    conn: &mut sqlx::AnyConnection,
    extras: &ScheduledTaskRunExtras,
) -> Result<(), DbError> {
    let labels_json = serde_json::to_string(&extras.labels)?;
    let org_id_expression = if crate::db_time::conn_is_postgres(conn) {
        "CAST(? AS UUID)"
    } else {
        "?"
    };
    let template = format!(
        r#"
        INSERT INTO scheduled_task_run_extras (
            id, run_id, org_id, override_prompt, labels_json, created_at
        ) VALUES (
            ?, ?, {org_id_expression}, ?, ?, ?
        )
        "#,
    );
    let sql = portable_conn(conn, &template);
    sqlx::query(&sql)
        .bind(&extras.id)
        .bind(&extras.run_id)
        .bind(&extras.org_id)
        .bind(extras.override_prompt.as_deref())
        .bind(labels_json)
        .bind(extras.created_at.to_rfc3339())
        .execute(conn)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------
// Row decoding
// ---------------------------------------------------------------------

/// Every `scheduled_tasks` column [`map_task_row`] reads.
const TASK_COLUMNS: &str = "id, org_id, name, description, status, paused_until, \
     schedule_spec_json, target_spec_json, concurrency_policy, misfire_policy_json, \
     history_retention_json, next_fire_at, last_fire_at, last_run_state, \
     consecutive_failure_count, timeout_secs, notify_on_failure, created_at, updated_at, \
     workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id, \
     owner_scope, owner_json, retired_at";

/// Insert `task` on `conn`. With `if_absent`, a row that already holds its id
/// or its `(org_id, name)` is left as it is (`ON CONFLICT DO NOTHING`, which
/// SQLite and PostgreSQL both accept without a conflict target); whether a row
/// was inserted.
async fn insert_task_on(
    conn: &mut sqlx::AnyConnection,
    task: &ScheduledTask,
    if_absent: bool,
) -> Result<bool, DbError> {
    let schedule_json = serde_json::to_string(&task.schedule)?;
    let target_json = serde_json::to_string(&task.target)?;
    let misfire_json = serde_json::to_string(&task.misfire_policy)?;
    let retention_json = serde_json::to_string(&task.history_retention)?;
    let (owner_extension, owner_part_kind, owner_part_id, owner_scope, owner_json) =
        owner_columns(task.owner.as_ref())?;
    let org_id_expression = if crate::db_time::conn_is_postgres(conn) {
        "CAST(? AS UUID)"
    } else {
        "?"
    };
    let on_conflict = if if_absent {
        "ON CONFLICT DO NOTHING"
    } else {
        ""
    };
    let template = format!(
        r#"
        INSERT INTO scheduled_tasks (
            id, org_id, name, description, status, paused_until,
            schedule_spec_json, target_spec_json,
            concurrency_policy, misfire_policy_json, history_retention_json,
            next_fire_at, last_fire_at, last_run_state,
            consecutive_failure_count, timeout_secs, notify_on_failure,
            created_at, updated_at,
            workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
            owner_scope, owner_json, retired_at
        ) VALUES (
            ?, {org_id_expression}, ?, ?, ?, ?,
            ?, ?,
            ?, ?, ?,
            ?, ?, ?,
            ?, ?, ?,
            ?, ?,
            ?, ?, ?, ?, ?,
            ?, ?, ?
        ) {on_conflict}
        "#,
    );
    let sql = portable_conn(conn, &template);
    let result = sqlx::query(&sql)
        .bind(&task.id)
        .bind(&task.org_id)
        .bind(&task.name)
        .bind(task.description.as_deref())
        .bind(task.status.as_db_str())
        .bind(task.paused_until.map(|t| t.to_rfc3339()))
        .bind(schedule_json)
        .bind(target_json)
        .bind(task.concurrency_policy.as_db_str())
        .bind(misfire_json)
        .bind(retention_json)
        .bind(task.next_fire_at.map(|t| t.to_rfc3339()))
        .bind(task.last_fire_at.map(|t| t.to_rfc3339()))
        .bind(task.last_run_state.map(|s| s.as_db_str().to_string()))
        .bind(task.consecutive_failure_count as i64)
        .bind(task.timeout_secs.map(|v| v as i64))
        .bind(if task.notify_on_failure { 1_i64 } else { 0_i64 })
        .bind(task.created_at.to_rfc3339())
        .bind(task.updated_at.to_rfc3339())
        .bind(task.workspace_uid.as_deref())
        .bind(task.repository_id)
        .bind(owner_extension)
        .bind(owner_part_kind)
        .bind(owner_part_id)
        .bind(owner_scope)
        .bind(owner_json)
        .bind(task.retired_at.map(|t| t.to_rfc3339()))
        .execute(conn)
        .await?;
    Ok(result.rows_affected() == 1)
}

const SELECT_TASK_SQL: &str = r#"
    SELECT id, org_id, name, description, status, paused_until,
           schedule_spec_json, target_spec_json,
           concurrency_policy, misfire_policy_json, history_retention_json,
           next_fire_at, last_fire_at, last_run_state,
           consecutive_failure_count, timeout_secs, notify_on_failure,
           created_at, updated_at,
           workspace_uid, repository_id, owner_extension, owner_part_kind, owner_part_id,
           owner_scope, owner_json, retired_at
    FROM scheduled_tasks
    WHERE id = ? AND org_id = ?
"#;

const SELECT_RUN_SQL: &str = r#"
    SELECT id, scheduled_task_id, org_id, fire_at,
           started_at, ended_at, state,
           target_session_id, target_task_id,
           error, skipped_reason, failure_reason, metadata_json, created_at
    FROM scheduled_task_runs
    WHERE id = ? AND org_id = ?
"#;

fn map_task_row(row: &sqlx::any::AnyRow) -> Result<ScheduledTask, DbError> {
    let id: String = row.try_get("id")?;
    let org_id: String = row.try_get("org_id")?;
    let name: String = row.try_get("name")?;
    let description: Option<String> = row.try_get("description")?;
    let status_str: String = row.try_get("status")?;
    let paused_until: Option<String> = row.try_get("paused_until")?;
    let schedule_json: String = row.try_get("schedule_spec_json")?;
    let target_json: String = row.try_get("target_spec_json")?;
    let concurrency_policy_str: String = row.try_get("concurrency_policy")?;
    let misfire_json: String = row.try_get("misfire_policy_json")?;
    let retention_json: String = row.try_get("history_retention_json")?;
    let next_fire_at: Option<String> = row.try_get("next_fire_at")?;
    let last_fire_at: Option<String> = row.try_get("last_fire_at")?;
    let last_run_state_str: Option<String> = row.try_get("last_run_state")?;
    let consecutive_failure_count: i64 = row.try_get("consecutive_failure_count")?;
    let timeout_secs: Option<i64> = row.try_get("timeout_secs")?;
    let notify_on_failure_int: i64 = row.try_get("notify_on_failure")?;
    let created_at: String = row.try_get("created_at")?;
    let updated_at: String = row.try_get("updated_at")?;
    let workspace_uid: Option<String> = row.try_get("workspace_uid")?;
    let repository_id: Option<i64> = row.try_get("repository_id")?;
    let retired_at: Option<String> = row.try_get("retired_at")?;
    let owner = map_owner(row)?;

    let status = ScheduledTaskStatus::from_db_str(&status_str)
        .ok_or_else(|| DbError::generic(format!("invalid status in DB: {status_str:?}")))?;
    let concurrency_policy =
        ConcurrencyPolicy::from_db_str(&concurrency_policy_str).ok_or_else(|| {
            DbError::generic(format!(
                "invalid concurrency_policy in DB: {concurrency_policy_str:?}"
            ))
        })?;
    let last_run_state = match last_run_state_str {
        Some(s) => Some(
            RunState::from_db_str(&s)
                .ok_or_else(|| DbError::generic(format!("invalid last_run_state in DB: {s:?}")))?,
        ),
        None => None,
    };
    let schedule: ScheduleSpec = serde_json::from_str(&schedule_json)?;
    let target: ScheduledTaskSpec = serde_json::from_str(&target_json)?;
    let misfire_policy: MisfirePolicy = serde_json::from_str(&misfire_json)?;
    let history_retention: HistoryRetention = serde_json::from_str(&retention_json)?;

    Ok(ScheduledTask {
        id,
        org_id,
        name,
        description,
        status,
        paused_until: opt_rfc3339(paused_until.as_deref())?,
        schedule,
        target,
        concurrency_policy,
        misfire_policy,
        history_retention,
        next_fire_at: opt_rfc3339(next_fire_at.as_deref())?,
        last_fire_at: opt_rfc3339(last_fire_at.as_deref())?,
        last_run_state,
        consecutive_failure_count: clamp_u32(
            consecutive_failure_count,
            "consecutive_failure_count",
        )?,
        timeout_secs: match timeout_secs {
            Some(v) => Some(clamp_u32(v, "timeout_secs")?),
            None => None,
        },
        notify_on_failure: notify_on_failure_int != 0,
        created_at: parse_rfc3339(&created_at)?,
        updated_at: parse_rfc3339(&updated_at)?,
        workspace_uid,
        repository_id,
        owner,
        retired_at: opt_rfc3339(retired_at.as_deref())?,
    })
}

/// The owner a row's `owner_*` columns and `owner_json` record, or `None` for
/// a manual task. The key columns are authoritative; `owner_json` carries the
/// display and enforcement facts beside them.
fn map_owner(row: &sqlx::any::AnyRow) -> Result<Option<ScheduledTaskOwner>, DbError> {
    let extension: Option<String> = row.try_get("owner_extension")?;
    let Some(extension) = extension else {
        return Ok(None);
    };
    let part_kind: Option<String> = row.try_get("owner_part_kind")?;
    let part_id: Option<String> = row.try_get("owner_part_id")?;
    let scope_text: Option<String> = row.try_get("owner_scope")?;
    let owner_json: Option<String> = row.try_get("owner_json")?;
    let (Some(part_kind), Some(part_id), Some(scope_text)) = (part_kind, part_id, scope_text)
    else {
        return Err(DbError::generic(format!(
            "scheduled task owned by Extension {extension:?} has an incomplete owner key"
        )));
    };
    let scope = InstantiationScope::parse_canonical(&scope_text)
        .ok_or_else(|| DbError::generic(format!("invalid owner_scope in DB: {scope_text:?}")))?;
    let facts: OwnerFacts = match owner_json.as_deref() {
        Some(json) => serde_json::from_str(json)?,
        None => OwnerFacts::default(),
    };
    Ok(Some(ScheduledTaskOwner {
        key: PracticeOwnerKey {
            extension,
            part_kind,
            part_id,
            scope,
        },
        extension_title: facts.extension_title,
        on_retire: facts.on_retire,
        controls: facts.controls,
        error: facts.error,
    }))
}

/// What `owner_json` stores: the owner facts other than its key.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct OwnerFacts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extension_title: Option<String>,
    #[serde(default)]
    on_retire: OnRetire,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    controls: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// The owner columns of `owner`: the key's four parts and `owner_json`, all
/// `None` for a manual task.
type OwnerColumns = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn owner_columns(owner: Option<&ScheduledTaskOwner>) -> Result<OwnerColumns, DbError> {
    let Some(owner) = owner else {
        return Ok((None, None, None, None, None));
    };
    let facts = OwnerFacts {
        extension_title: owner.extension_title.clone(),
        on_retire: owner.on_retire,
        controls: owner.controls.clone(),
        error: owner.error.clone(),
    };
    Ok((
        Some(owner.key.extension.clone()),
        Some(owner.key.part_kind.clone()),
        Some(owner.key.part_id.clone()),
        Some(owner.key.scope.canonical()),
        Some(serde_json::to_string(&facts)?),
    ))
}

fn map_run_row(row: &sqlx::any::AnyRow) -> Result<ScheduledTaskRun, DbError> {
    let id: ScheduledTaskRunId = row.try_get("id")?;
    let scheduled_task_id: String = row.try_get("scheduled_task_id")?;
    let org_id: String = row.try_get("org_id")?;
    let fire_at: String = row.try_get("fire_at")?;
    let started_at: Option<String> = row.try_get("started_at")?;
    let ended_at: Option<String> = row.try_get("ended_at")?;
    let state_str: String = row.try_get("state")?;
    let target_session_id: Option<String> = row.try_get("target_session_id")?;
    let target_task_id: Option<String> = row.try_get("target_task_id")?;
    let error: Option<String> = row.try_get("error")?;
    let skipped_reason: Option<String> = row.try_get("skipped_reason")?;
    let failure_reason: Option<String> = row.try_get("failure_reason")?;
    let metadata_json: Option<String> = row.try_get("metadata_json")?;
    let created_at: String = row.try_get("created_at")?;

    let state = RunState::from_db_str(&state_str)
        .ok_or_else(|| DbError::generic(format!("invalid state in DB: {state_str:?}")))?;
    let metadata_json = match metadata_json {
        Some(s) => Some(serde_json::from_str(&s)?),
        None => None,
    };

    Ok(ScheduledTaskRun {
        id,
        scheduled_task_id,
        org_id,
        fire_at: parse_rfc3339(&fire_at)?,
        started_at: opt_rfc3339(started_at.as_deref())?,
        ended_at: opt_rfc3339(ended_at.as_deref())?,
        state,
        target_session_id,
        target_task_id,
        error,
        skipped_reason,
        failure_reason,
        metadata_json,
        created_at: parse_rfc3339(&created_at)?,
    })
}

fn map_run_extras_row(row: &sqlx::any::AnyRow) -> Result<ScheduledTaskRunExtras, DbError> {
    let id: String = row.try_get("id")?;
    let run_id: ScheduledTaskRunId = row.try_get("run_id")?;
    let org_id: String = row.try_get("org_id")?;
    let override_prompt: Option<String> = row.try_get("override_prompt")?;
    let labels_json: String = row.try_get("labels_json")?;
    let created_at: String = row.try_get("created_at")?;
    let labels: Vec<String> = serde_json::from_str(&labels_json)?;
    Ok(ScheduledTaskRunExtras {
        id,
        run_id,
        org_id,
        override_prompt,
        labels,
        created_at: parse_rfc3339(&created_at)?,
    })
}

fn parse_rfc3339(s: &str) -> Result<DateTime<Utc>, DbError> {
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|e| DbError::generic(format!("invalid RFC3339 timestamp {s:?}: {e}")))
}

fn opt_rfc3339(s: Option<&str>) -> Result<Option<DateTime<Utc>>, DbError> {
    match s {
        Some(v) => Ok(Some(parse_rfc3339(v)?)),
        None => Ok(None),
    }
}

fn clamp_u32(value: i64, field: &str) -> Result<u32, DbError> {
    if value < 0 {
        return Err(DbError::generic(format!(
            "negative value for `{field}` column: {value}"
        )));
    }
    if value > u32::MAX as i64 {
        return Err(DbError::generic(format!(
            "value for `{field}` column overflows u32: {value}"
        )));
    }
    Ok(value as u32)
}

fn validate_tenant_id(s: &str) -> Result<(), DbError> {
    if s.is_empty() {
        return Err(DbError::generic(
            "org_id must be non-empty; refusing cross-tenant query",
        ));
    }
    Ok(())
}

/// Detect a UNIQUE constraint violation from an `sqlx::Error`.
///
/// Used to translate the `INSERT` race on
/// `(scheduled_task_id, fire_at)` into [`DbError::DuplicateFire`].
/// We deliberately do not use `sqlx::Error::Database::is_unique_violation`
/// directly because `sqlx-Any` does not propagate that helper across
/// backends consistently; matching the message text covers both the
/// SQLite ("UNIQUE constraint failed") and Postgres
/// ("duplicate key value violates unique constraint") forms in one
/// place.
fn is_unique_violation(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => {
            let msg = db_err.message().to_ascii_lowercase();
            msg.contains("unique constraint")
                || msg.contains("unique violation")
                || msg.contains("duplicate key")
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------
// Unit tests (in-module).  Heavier integration tests live in
// `tests/scheduled_tasks_integration.rs`.
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[test]
    fn unique_violation_detection_matches_known_messages() {
        // We can't easily construct an `sqlx::Error::Database` in a
        // unit test without a live connection, so the integration
        // tests cover the real detection path.  This test just
        // documents which substrings the detector treats as a
        // unique-violation signal; if a future sqlx upgrade changes
        // the wording, the integration test
        // `scheduled_task_runs_unique_fire_at` fails first.
        for msg in [
            "UNIQUE constraint failed: scheduled_task_runs...",
            "duplicate key value violates unique constraint",
            "unique violation on (scheduled_task_id, fire_at)",
        ] {
            assert!(
                msg.to_ascii_lowercase().contains("unique constraint")
                    || msg.to_ascii_lowercase().contains("unique violation")
                    || msg.to_ascii_lowercase().contains("duplicate key")
            );
        }
    }
}
