// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-process system-task handlers for the Scheduled Tasks Runner.
//!
//! The server's fire dispatcher
//! ([`crate::scheduled_launch::AdmittingFireDispatcher`]) consults a
//! [`SystemTaskHandler`] before admitting each
//! [`ScheduledTaskSpec::Task`] fire as a task launch.  This module
//! supplies the host-side handler that recognises Phase F.13's
//! audit-log reaper sentinel payload and routes it to
//! [`ah_delegated_agent_session::audit_log_reap_run_for_tenant`]
//! instead of a task launch.
//!
//! System tasks live alongside user-authored scheduled tasks in the
//! `scheduled_tasks` table; the seeding helper in this module
//! [`ensure_audit_log_reap_seeded`] inserts the canonical row on
//! daemon startup (idempotent on restart).

use ah_delegated_agent_session::{
    AUDIT_LOG_REAP_DEFAULT_RETENTION_DAYS, AUDIT_LOG_REAP_TASK_ID, AUDIT_LOG_REAP_TASK_NAME,
    audit_log_reap_build_payload, audit_log_reap_payload_matches,
    audit_log_reap_payload_retention_days, audit_log_reap_run_for_tenant,
};
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{DEFAULT_TENANT_ID, ScheduledTasksStore};
use ah_scheduled_tasks_runtime::fire_dispatcher::{
    DispatchError, SystemTaskHandler, SystemTaskOutcome,
};
use async_trait::async_trait;
use chrono::Utc;
use sqlx::AnyPool;

/// In-process handler for the audit-log reaper sentinel
/// (`{"kind": "system.audit_log_reap"}`).
///
/// Carries the database pool needed by the reaper.  Other system
/// kinds added later can be composed into a multiplexing handler that
/// dispatches by sentinel `kind`.
#[derive(Clone)]
pub struct AuditLogReapHandler {
    pool: AnyPool,
}

impl AuditLogReapHandler {
    /// Construct a new handler bound to the host's database pool.
    pub fn new(pool: AnyPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl SystemTaskHandler for AuditLogReapHandler {
    async fn try_handle(
        &self,
        task: &ScheduledTask,
        _run: &ScheduledTaskRun,
        task_payload_json: &serde_json::Value,
    ) -> Result<SystemTaskOutcome, DispatchError> {
        if !audit_log_reap_payload_matches(task_payload_json) {
            return Ok(SystemTaskOutcome::NotHandled);
        }
        let retention_days = audit_log_reap_payload_retention_days(task_payload_json);
        let now = Utc::now();
        match audit_log_reap_run_for_tenant(&self.pool, &task.org_id, retention_days, now).await {
            Ok(stats) => {
                let metadata = serde_json::json!({
                    "kind": "system.audit_log_reap",
                    "agents_visited": stats.agents_visited,
                    "rows_deleted": stats.rows_deleted,
                    "rows_redacted": stats.rows_redacted,
                    "errors": stats.errors,
                });
                Ok(SystemTaskOutcome::Handled {
                    metadata: Some(metadata),
                })
            }
            Err(err) => Err(DispatchError::Rejected(format!(
                "audit-log reaper failed: {err}"
            ))),
        }
    }
}

/// In-process handler for the email follow-up sentinel
/// (`{"kind": "system.email_follow_up", "threadId": ...}`): the payload of the
/// one-shot (`at`) scheduled task that is a tracked thread's follow-up
/// (`specs/Communication-Channels.md` EML-AREQ3). When it fires it prepares the
/// reminder under the approval rules ([`crate::email_correspondence`]); it never
/// launches a task.
#[derive(Clone)]
pub struct EmailFollowUpHandler {
    state: crate::state::AppState,
}

impl EmailFollowUpHandler {
    /// A handler preparing reminders on `state`'s server.
    pub fn new(state: crate::state::AppState) -> Self {
        Self { state }
    }
}

#[async_trait]
impl SystemTaskHandler for EmailFollowUpHandler {
    async fn try_handle(
        &self,
        task: &ScheduledTask,
        _run: &ScheduledTaskRun,
        task_payload_json: &serde_json::Value,
    ) -> Result<SystemTaskOutcome, DispatchError> {
        if task_payload_json.get("kind").and_then(|kind| kind.as_str())
            != Some(crate::email_correspondence::FOLLOW_UP_KIND)
        {
            return Ok(SystemTaskOutcome::NotHandled);
        }
        let thread_id = task_payload_json
            .get("threadId")
            .and_then(|id| id.as_str())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                DispatchError::Rejected("an email follow-up names no thread".to_string())
            })?;
        let outcome = crate::email_correspondence::on_follow_up_due(&self.state, task, thread_id)
            .await
            .map_err(|error| {
                DispatchError::Rejected(format!("the email follow-up failed: {error}"))
            })?;
        let metadata = match outcome {
            crate::email_correspondence::FollowUpOutcome::Prepared { request_id, state } => {
                serde_json::json!({
                    "kind": crate::email_correspondence::FOLLOW_UP_KIND,
                    "threadId": thread_id,
                    "reminderRequestId": request_id,
                    "reminderState": state,
                })
            }
            crate::email_correspondence::FollowUpOutcome::Skipped(reason) => {
                serde_json::json!({
                    "kind": crate::email_correspondence::FOLLOW_UP_KIND,
                    "threadId": thread_id,
                    "skipped": reason,
                })
            }
        };
        Ok(SystemTaskOutcome::Handled {
            metadata: Some(metadata),
        })
    }
}

/// Several system-task handlers as one: each is asked in turn and the first
/// that owns the payload runs it.
pub struct ChainedSystemTaskHandler {
    handlers: Vec<std::sync::Arc<dyn SystemTaskHandler>>,
}

impl ChainedSystemTaskHandler {
    /// The handlers, asked in the order given.
    pub fn new(handlers: Vec<std::sync::Arc<dyn SystemTaskHandler>>) -> Self {
        Self { handlers }
    }
}

#[async_trait]
impl SystemTaskHandler for ChainedSystemTaskHandler {
    async fn try_handle(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        task_payload_json: &serde_json::Value,
    ) -> Result<SystemTaskOutcome, DispatchError> {
        for handler in &self.handlers {
            match handler.try_handle(task, run, task_payload_json).await? {
                SystemTaskOutcome::NotHandled => {}
                handled => return Ok(handled),
            }
        }
        Ok(SystemTaskOutcome::NotHandled)
    }
}

/// Idempotently seed the canonical audit-log-reap scheduled task into
/// the `scheduled_tasks` table.  Restarting the daemon does NOT
/// duplicate the row -- the helper checks for an existing row keyed
/// on [`AUDIT_LOG_REAP_TASK_ID`] before inserting.
///
/// The row is owned by the [`DEFAULT_TENANT_ID`].  Operators that
/// want per-tenant retention sweeps can call this helper once per
/// tenant during their own onboarding hook.
pub async fn ensure_audit_log_reap_seeded(
    pool: &AnyPool,
    retention_days: u32,
) -> Result<bool, String> {
    ensure_audit_log_reap_seeded_for_tenant(pool, DEFAULT_TENANT_ID, retention_days).await
}

/// Tenant-aware variant of [`ensure_audit_log_reap_seeded`].
pub async fn ensure_audit_log_reap_seeded_for_tenant(
    pool: &AnyPool,
    org_id: &str,
    retention_days: u32,
) -> Result<bool, String> {
    let store = ScheduledTasksStore::new(pool);
    // Check for an existing row keyed on the canonical id. The one-shot
    // migrator must have prepared this relation before serving starts, so a
    // permission or relation error is a startup failure rather than "not found".
    match store.get_task(org_id, AUDIT_LOG_REAP_TASK_ID).await {
        Ok(Some(existing)) => {
            if let Some(repaired) = repaired_audit_log_reap_task(existing, Utc::now())? {
                store
                    .update_task(&repaired)
                    .await
                    .map_err(|e| format!("audit-log reaper seed repair failed: {e}"))?;
            }
            return Ok(false);
        }
        Ok(None) => {}
        Err(err) => {
            return Err(format!("audit-log reaper seed lookup failed: {err}"));
        }
    }
    let task = audit_log_reap_task(org_id, retention_days, Utc::now())?;
    store
        .create_task(&task)
        .await
        .map_err(|e| format!("audit-log reaper seed: create_task failed: {e}"))?;
    Ok(true)
}

/// The canonical audit-log reaper task for `org_id`, created enabled at `now`
/// with its first fire. Built outside the async seeding function so the
/// server's boot poll frames stay small.
fn audit_log_reap_task(
    org_id: &str,
    retention_days: u32,
    now: chrono::DateTime<Utc>,
) -> Result<ScheduledTask, String> {
    let mut task = ScheduledTask {
        id: AUDIT_LOG_REAP_TASK_ID.to_string(),
        org_id: org_id.to_string(),
        name: AUDIT_LOG_REAP_TASK_NAME.to_string(),
        description: Some(
            "F.13 cost-budget daily reaper: prunes per-agent audit-log rows past audit_retention_days."
                .to_string(),
        ),
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "@daily".to_string(),
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: Some("Daily audit-log retention sweep".to_string()),
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: audit_log_reap_build_payload(retention_days),
        },
        concurrency_policy: ConcurrencyPolicy::Forbid,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention {
            max_runs: Some(30),
            max_age_days: Some(60),
        },
        next_fire_at: None,
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: Some(3600),
        notify_on_failure: true,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    };
    // Its first fire, like any task created enabled.
    task.next_fire_at = ah_scheduled_tasks_parser::scheduled_next_fire_at(&task, now)
        .map_err(|e| format!("audit-log reaper schedule: {e}"))?;
    Ok(task)
}

/// `existing` with its next fire when it is enabled and has none: a row
/// seeded before `next_fire_at` was computed never fires (issue
/// `2026-10-11-rest-created-scheduled-tasks-never-fire`). `None` when it
/// needs no repair.
fn repaired_audit_log_reap_task(
    mut existing: ScheduledTask,
    now: chrono::DateTime<Utc>,
) -> Result<Option<ScheduledTask>, String> {
    if existing.status != ScheduledTaskStatus::Enabled || existing.next_fire_at.is_some() {
        return Ok(None);
    }
    existing.next_fire_at = ah_scheduled_tasks_parser::scheduled_next_fire_at(&existing, now)
        .map_err(|e| format!("audit-log reaper schedule: {e}"))?;
    existing.updated_at = now;
    Ok(Some(existing))
}

/// Default retention window applied to the seeded row when the caller
/// does not configure one explicitly.  Re-exported here as a thin
/// adapter so the REST server doesn't have to import the reaper
/// module just to seed the row.
pub const DEFAULT_RETENTION_DAYS: u32 = AUDIT_LOG_REAP_DEFAULT_RETENTION_DAYS;

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{Database, PoolConfig};
    use tempfile::TempDir;

    async fn setup_pool() -> (AnyPool, TempDir) {
        let tempdir = TempDir::new().expect("tempdir");
        let db_path = tempdir.path().join("ah.sqlite");
        // Drop the `//` on purpose: sqlx's sqlite URL parser interprets
        // `sqlite://X:\path\ah.sqlite` as URL-with-authority (host=`X:\path`,
        // rest of the path is broken), which fails on Windows. The
        // slashless `sqlite:<path>?…` shape (already used by
        // ah-cli::agent::access_point.rs) works on both hosts because
        // sqlx treats it as opaque path text.
        let url = format!("sqlite:{}?mode=rwc", db_path.display());
        let db = Database::open(&url, &PoolConfig::default()).await.expect("open");
        (db.pool().clone(), tempdir)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn audit_log_reaper_idempotent_on_restart() {
        let (pool, _td) = setup_pool().await;
        let inserted_first = ensure_audit_log_reap_seeded(&pool, 90).await.expect("seed1");
        let inserted_second = ensure_audit_log_reap_seeded(&pool, 90).await.expect("seed2");
        assert!(inserted_first, "first call must insert");
        assert!(!inserted_second, "second call must be a no-op");
        // Verify the row exists with the canonical id.
        let store = ScheduledTasksStore::new(&pool);
        let row = store
            .get_task(DEFAULT_TENANT_ID, AUDIT_LOG_REAP_TASK_ID)
            .await
            .expect("get")
            .expect("row");
        assert_eq!(row.name, AUDIT_LOG_REAP_TASK_NAME);
        match row.target {
            ScheduledTaskSpec::Task { task_payload_json } => {
                assert!(audit_log_reap_payload_matches(&task_payload_json));
                assert_eq!(
                    audit_log_reap_payload_retention_days(&task_payload_json),
                    90
                );
            }
            _ => panic!("expected Task target"),
        }
        // And only ONE row exists for the audit-log reaper id.
        let rows = store.list_tasks(DEFAULT_TENANT_ID, false).await.expect("list");
        let reaper_rows: Vec<_> = rows.iter().filter(|t| t.id == AUDIT_LOG_REAP_TASK_ID).collect();
        assert_eq!(reaper_rows.len(), 1);
    }

    /// The seeded reaper fires (issue
    /// `2026-10-11-rest-created-scheduled-tasks-never-fire`: it was seeded
    /// with no `next_fire_at`), and a row an older server seeded that way is
    /// given its next fire on restart.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn audit_log_reaper_seed_has_a_next_fire_and_repairs_an_old_seed() {
        let (pool, _td) = setup_pool().await;
        assert!(ensure_audit_log_reap_seeded(&pool, 90).await.expect("seed"));
        let store = ScheduledTasksStore::new(&pool);
        let mut row = store
            .get_task(DEFAULT_TENANT_ID, AUDIT_LOG_REAP_TASK_ID)
            .await
            .expect("get")
            .expect("row");
        assert!(row.next_fire_at.is_some_and(|next| next > row.created_at));
        // An old seed: no next fire.
        row.next_fire_at = None;
        store.update_task(&row).await.expect("strip next_fire_at");
        assert!(!ensure_audit_log_reap_seeded(&pool, 90).await.expect("reseed"));
        let repaired = store
            .get_task(DEFAULT_TENANT_ID, AUDIT_LOG_REAP_TASK_ID)
            .await
            .expect("get")
            .expect("row");
        assert!(
            repaired.next_fire_at.is_some(),
            "the old seed was not repaired"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn audit_log_reaper_handler_recognises_sentinel_payload() {
        let (pool, _td) = setup_pool().await;
        let handler = AuditLogReapHandler::new(pool.clone());
        let task = ScheduledTask {
            id: "stk".into(),
            org_id: DEFAULT_TENANT_ID.into(),
            name: "test".into(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule: ScheduleSpec {
                trigger: ScheduleTrigger::Cron {
                    expression: "@daily".into(),
                },
                timezone: "UTC".into(),
                jitter_secs: 0,
                natural_language_hint: None,
            },
            target: ScheduledTaskSpec::Task {
                task_payload_json: audit_log_reap_build_payload(90),
            },
            concurrency_policy: ConcurrencyPolicy::Forbid,
            misfire_policy: MisfirePolicy::RunOnce,
            history_retention: HistoryRetention::default(),
            next_fire_at: None,
            last_fire_at: None,
            last_run_state: None,
            consecutive_failure_count: 0,
            timeout_secs: None,
            notify_on_failure: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        };
        let run = ScheduledTaskRun {
            id: "run".into(),
            scheduled_task_id: "stk".into(),
            org_id: DEFAULT_TENANT_ID.into(),
            fire_at: Utc::now(),
            started_at: None,
            ended_at: None,
            state: ah_domain_types::scheduled_task::RunState::Pending,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: None,
            created_at: Utc::now(),
        };
        let outcome = handler
            .try_handle(&task, &run, &audit_log_reap_build_payload(90))
            .await
            .expect("handle ok");
        let SystemTaskOutcome::Handled { metadata } = outcome else {
            panic!("expected Handled");
        };
        let meta = metadata.expect("metadata");
        assert_eq!(meta["kind"], "system.audit_log_reap");
        // Without any agents seeded the sweep visits zero rows but is
        // still a successful no-op.
        assert_eq!(meta["agents_visited"], 0);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn audit_log_reaper_handler_passes_through_non_sentinel_payload() {
        let (pool, _td) = setup_pool().await;
        let handler = AuditLogReapHandler::new(pool.clone());
        let task = ScheduledTask {
            id: "stk".into(),
            org_id: DEFAULT_TENANT_ID.into(),
            name: "user".into(),
            description: None,
            status: ScheduledTaskStatus::Enabled,
            paused_until: None,
            schedule: ScheduleSpec {
                trigger: ScheduleTrigger::Cron {
                    expression: "0 0 * * *".into(),
                },
                timezone: "UTC".into(),
                jitter_secs: 0,
                natural_language_hint: None,
            },
            target: ScheduledTaskSpec::Task {
                task_payload_json: serde_json::json!({"kind": "user.task"}),
            },
            concurrency_policy: ConcurrencyPolicy::Allow,
            misfire_policy: MisfirePolicy::RunOnce,
            history_retention: HistoryRetention::default(),
            next_fire_at: None,
            last_fire_at: None,
            last_run_state: None,
            consecutive_failure_count: 0,
            timeout_secs: None,
            notify_on_failure: false,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            workspace_uid: None,
            repository_id: None,
            owner: None,
            retired_at: None,
        };
        let run = ScheduledTaskRun {
            id: "run".into(),
            scheduled_task_id: "stk".into(),
            org_id: DEFAULT_TENANT_ID.into(),
            fire_at: Utc::now(),
            started_at: None,
            ended_at: None,
            state: ah_domain_types::scheduled_task::RunState::Pending,
            target_session_id: None,
            target_task_id: None,
            error: None,
            skipped_reason: None,
            failure_reason: None,
            metadata_json: None,
            created_at: Utc::now(),
        };
        let outcome = handler
            .try_handle(&task, &run, &serde_json::json!({"kind": "user.task"}))
            .await
            .expect("handle ok");
        assert!(matches!(outcome, SystemTaskOutcome::NotHandled));
    }
}
