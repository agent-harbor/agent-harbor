// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-process system-task handlers for the Scheduled Tasks Runner.
//!
//! The Phase S [`ah_scheduled_tasks_runtime::RestFireDispatcher`] consults a
//! [`SystemTaskHandler`] before POSTing each
//! [`ScheduledTaskSpec::Task`] fire to `/api/v1/tasks`.  This module
//! supplies the host-side handler that recognises Phase F.13's
//! audit-log reaper sentinel payload and routes it to
//! [`ah_delegated_agent_session::audit_log_reap_run_for_tenant`]
//! instead of the regular REST round-trip.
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
use ah_local_db::{
    DEFAULT_TENANT_ID, ScheduledTasksStore, SessionSuggestionStore, TenantContext, TenantId,
};
use ah_scheduled_tasks_runtime::fire_dispatcher::{
    DispatchError, SystemTaskHandler, SystemTaskOutcome,
};
use async_trait::async_trait;
use chrono::Utc;
use sqlx::AnyPool;
use std::sync::Arc;

use crate::state::AppState;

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
        match audit_log_reap_run_for_tenant(&self.pool, &task.tenant_id, retention_days, now).await
        {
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
    tenant_id: &str,
    retention_days: u32,
) -> Result<bool, String> {
    let store = ScheduledTasksStore::new(pool);
    // Check for an existing row keyed on the canonical id.  We swallow
    // get_task errors as "not found" because a fresh database may not
    // have the table yet during early-boot ordering.
    match store.get_task(tenant_id, AUDIT_LOG_REAP_TASK_ID).await {
        Ok(Some(_)) => return Ok(false),
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                error = %err,
                "audit-log reaper seed: get_task failed; skipping seeding"
            );
            return Ok(false);
        }
    }
    let now = Utc::now();
    let task = ScheduledTask {
        id: AUDIT_LOG_REAP_TASK_ID.to_string(),
        tenant_id: tenant_id.to_string(),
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
    };
    store
        .create_task(&task)
        .await
        .map_err(|e| format!("audit-log reaper seed: create_task failed: {e}"))?;
    Ok(true)
}

/// Default retention window applied to the seeded row when the caller
/// does not configure one explicitly.  Re-exported here as a thin
/// adapter so the REST server doesn't have to import the reaper
/// module just to seed the row.
pub const DEFAULT_RETENTION_DAYS: u32 = AUDIT_LOG_REAP_DEFAULT_RETENTION_DAYS;

// ─────────────────────────────────────────────────────────────────────────────
// WS10 — Session-Sharing M9 auto-approval-after-delay reaper
// ─────────────────────────────────────────────────────────────────────────────
//
// `ApprovalPolicy::AutoAfterDelay` resolves (via `resolve_auto_approval`) to
// `AutoApproveAfterDelay`, and `submit_suggestion` holds the proposal recorded
// with `hold_reason = "auto_after_delay"` — but the immediate-approve path never
// touches it. This reaper is the missing background timer: a periodic system
// scheduled task that finds pending `auto_after_delay` proposals whose delay has
// lapsed (`created_at + delay <= now`) and auto-approves + delivers each through
// the SAME approve→deliver path the human approve handler uses
// (`handlers::suggestions::auto_approve_after_delay`, which reuses
// `resolve_and_deliver`/`deliver_approved`). It mirrors the audit-log reaper
// above: an in-process `SystemTaskHandler` dispatched by sentinel `kind`, plus
// an idempotent seeder for the canonical row.

/// Sentinel `kind` identifying the auto-approval-after-delay reaper task in a
/// `ScheduledTaskSpec::Task { task_payload_json }` payload.
pub const AUTO_APPROVAL_REAP_KIND: &str = "system.auto_approval_reap";

/// Stable id for the seeded auto-approval-reap scheduled-task row (reserved, not
/// a per-boot UUID, so it stays identifiable and de-duplicable across restarts).
pub const AUTO_APPROVAL_REAP_TASK_ID: &str = "system-auto-approval-reap";

/// Stable name for the seeded auto-approval-reap scheduled-task row.
pub const AUTO_APPROVAL_REAP_TASK_NAME: &str = "system.auto_approval_reap.periodic";

/// The `hold_reason` a proposal held by `AutoApproveAfterDelay` carries (set by
/// `submit_suggestion`). The reaper only ever touches rows with this reason —
/// `await_human` (always-hold) and `advisory` proposals are left pending.
const AUTO_AFTER_DELAY_HOLD_REASON: &str = "auto_after_delay";

/// Default delay, in seconds, before an `AutoAfterDelay` proposal auto-approves
/// when no human intervenes. `ApprovalPolicy::AutoAfterDelay`
/// (`crates/ah-rest-api-contract/src/sharing.rs`) is a **fixed policy variant
/// that carries no `Duration`** — the proposal row likewise stores only
/// `created_at`, not a per-proposal delay — so the reaper applies this single
/// configurable default (carried on the seeded task's payload) uniformly. Five
/// minutes gives a human a window to intervene while still auto-advancing.
pub const AUTO_APPROVAL_REAP_DEFAULT_DELAY_SECS: u64 = 300;

/// How often the seeded auto-approval reaper fires. Shorter than the delay so a
/// lapsed proposal is picked up promptly (worst-case latency ≈ delay + interval).
const AUTO_APPROVAL_REAP_INTERVAL_SECS: u64 = 60;

/// Build the canonical `task_payload_json` for the auto-approval reaper: the
/// [`AUTO_APPROVAL_REAP_KIND`] sentinel plus the configured delay.
pub fn auto_approval_reap_build_payload(delay_secs: u64) -> serde_json::Value {
    serde_json::json!({
        "kind": AUTO_APPROVAL_REAP_KIND,
        "delay_secs": delay_secs,
    })
}

/// Returns true when `payload` carries the [`AUTO_APPROVAL_REAP_KIND`] sentinel.
pub fn auto_approval_reap_payload_matches(payload: &serde_json::Value) -> bool {
    payload
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .map(|s| s == AUTO_APPROVAL_REAP_KIND)
        .unwrap_or(false)
}

/// Extract the `delay_secs` field, falling back to
/// [`AUTO_APPROVAL_REAP_DEFAULT_DELAY_SECS`] when absent or malformed.
pub fn auto_approval_reap_payload_delay_secs(payload: &serde_json::Value) -> u64 {
    payload
        .get("delay_secs")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(AUTO_APPROVAL_REAP_DEFAULT_DELAY_SECS)
}

/// In-process handler for the auto-approval-after-delay reaper sentinel
/// (`{"kind": "system.auto_approval_reap"}`).
///
/// Carries the host [`AppState`] because auto-approval must deliver through the
/// full moderated-driving pipeline (session store + task controller + audit),
/// not just a database pool.
#[derive(Clone)]
pub struct AutoApprovalReapHandler {
    state: AppState,
}

impl AutoApprovalReapHandler {
    /// Construct a new handler bound to the host's application state.
    pub fn new(state: AppState) -> Self {
        Self { state }
    }
}

#[async_trait]
impl SystemTaskHandler for AutoApprovalReapHandler {
    async fn try_handle(
        &self,
        task: &ScheduledTask,
        _run: &ScheduledTaskRun,
        task_payload_json: &serde_json::Value,
    ) -> Result<SystemTaskOutcome, DispatchError> {
        if !auto_approval_reap_payload_matches(task_payload_json) {
            return Ok(SystemTaskOutcome::NotHandled);
        }
        let delay_secs = auto_approval_reap_payload_delay_secs(task_payload_json);
        // Delay lapsed when created_at + delay <= now, i.e. created_at <= now - delay.
        let now = Utc::now().timestamp();
        let cutoff = now.saturating_sub(delay_secs as i64);
        let tenant_id = task.tenant_id.clone();

        let store = SessionSuggestionStore::new(self.state.db.pool());
        let due = store
            .list_pending_held(&tenant_id, AUTO_AFTER_DELAY_HOLD_REASON, cutoff)
            .await
            .map_err(|e| {
                DispatchError::Rejected(format!("auto-approval reaper list_pending_held: {e}"))
            })?;

        let tenant_ctx =
            TenantId::new(tenant_id.clone()).map(TenantContext::new).unwrap_or_default();

        let mut approved: u64 = 0;
        let mut errors: u64 = 0;
        for rec in &due {
            match crate::handlers::suggestions::auto_approve_after_delay(
                &self.state,
                &tenant_ctx,
                &rec.session_id,
                &rec.id,
            )
            .await
            {
                Ok(_) => approved += 1,
                Err(err) => {
                    // A single failing proposal (e.g. its session already
                    // completed, or a concurrent human decision won the race)
                    // must not abort the sweep for the rest of the tenant.
                    tracing::warn!(
                        tenant = %tenant_id,
                        suggestion = %rec.id,
                        session = %rec.session_id,
                        error = %err,
                        "auto-approval reaper: per-proposal approve failed; continuing"
                    );
                    errors += 1;
                }
            }
        }
        let metadata = serde_json::json!({
            "kind": AUTO_APPROVAL_REAP_KIND,
            "due": due.len(),
            "approved": approved,
            "errors": errors,
        });
        Ok(SystemTaskOutcome::Handled {
            metadata: Some(metadata),
        })
    }
}

/// Idempotently seed the canonical auto-approval-after-delay reaper scheduled
/// task. Restart-safe: keyed on [`AUTO_APPROVAL_REAP_TASK_ID`], a second call is
/// a no-op. Owned by the [`DEFAULT_TENANT_ID`]; operators wanting per-tenant
/// sweeps call the tenant-aware variant once per tenant.
pub async fn ensure_auto_approval_reap_seeded(
    pool: &AnyPool,
    delay_secs: u64,
) -> Result<bool, String> {
    ensure_auto_approval_reap_seeded_for_tenant(pool, DEFAULT_TENANT_ID, delay_secs).await
}

/// Tenant-aware variant of [`ensure_auto_approval_reap_seeded`].
pub async fn ensure_auto_approval_reap_seeded_for_tenant(
    pool: &AnyPool,
    tenant_id: &str,
    delay_secs: u64,
) -> Result<bool, String> {
    let store = ScheduledTasksStore::new(pool);
    match store.get_task(tenant_id, AUTO_APPROVAL_REAP_TASK_ID).await {
        Ok(Some(_)) => return Ok(false),
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                error = %err,
                "auto-approval reaper seed: get_task failed; skipping seeding"
            );
            return Ok(false);
        }
    }
    let now = Utc::now();
    let task = ScheduledTask {
        id: AUTO_APPROVAL_REAP_TASK_ID.to_string(),
        tenant_id: tenant_id.to_string(),
        name: AUTO_APPROVAL_REAP_TASK_NAME.to_string(),
        description: Some(
            "Session-Sharing M9 auto-approval reaper: auto-approves + delivers moderated-driving \
             proposals held under ApprovalPolicy::AutoAfterDelay once their delay has lapsed."
                .to_string(),
        ),
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Interval {
                every_secs: AUTO_APPROVAL_REAP_INTERVAL_SECS,
                anchor_at: None,
            },
            timezone: "UTC".to_string(),
            jitter_secs: 0,
            natural_language_hint: Some("Periodic auto-approval-after-delay sweep".to_string()),
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: auto_approval_reap_build_payload(delay_secs),
        },
        concurrency_policy: ConcurrencyPolicy::Forbid,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention {
            max_runs: Some(50),
            max_age_days: Some(7),
        },
        next_fire_at: None,
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: Some(600),
        notify_on_failure: true,
        created_at: now,
        updated_at: now,
    };
    store
        .create_task(&task)
        .await
        .map_err(|e| format!("auto-approval reaper seed: create_task failed: {e}"))?;
    Ok(true)
}

/// Multiplexes several [`SystemTaskHandler`]s behind one handler, trying each in
/// order until one claims the payload ([`SystemTaskOutcome::Handled`]). The
/// [`RestFireDispatcher`](ah_scheduled_tasks_runtime::RestFireDispatcher) accepts
/// a single handler; this composite lets the REST server install both the
/// audit-log reaper and the auto-approval reaper (each recognising its own
/// sentinel `kind`) without touching the runtime crate.
#[derive(Clone)]
pub struct CompositeSystemTaskHandler {
    handlers: Vec<Arc<dyn SystemTaskHandler>>,
}

impl CompositeSystemTaskHandler {
    /// Build a composite from an ordered list of handlers.
    pub fn new(handlers: Vec<Arc<dyn SystemTaskHandler>>) -> Self {
        Self { handlers }
    }
}

#[async_trait]
impl SystemTaskHandler for CompositeSystemTaskHandler {
    async fn try_handle(
        &self,
        task: &ScheduledTask,
        run: &ScheduledTaskRun,
        task_payload_json: &serde_json::Value,
    ) -> Result<SystemTaskOutcome, DispatchError> {
        for handler in &self.handlers {
            match handler.try_handle(task, run, task_payload_json).await? {
                SystemTaskOutcome::Handled { metadata } => {
                    return Ok(SystemTaskOutcome::Handled { metadata });
                }
                SystemTaskOutcome::NotHandled => {}
            }
        }
        Ok(SystemTaskOutcome::NotHandled)
    }
}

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

    #[tokio::test]
    async fn auto_approval_reaper_idempotent_on_restart() {
        let (pool, _td) = setup_pool().await;
        let first = ensure_auto_approval_reap_seeded(&pool, 300).await.expect("seed1");
        let second = ensure_auto_approval_reap_seeded(&pool, 300).await.expect("seed2");
        assert!(first, "first call must insert");
        assert!(!second, "second call must be a no-op");
        let store = ScheduledTasksStore::new(&pool);
        let row = store
            .get_task(DEFAULT_TENANT_ID, AUTO_APPROVAL_REAP_TASK_ID)
            .await
            .expect("get")
            .expect("row");
        assert_eq!(row.name, AUTO_APPROVAL_REAP_TASK_NAME);
        match row.target {
            ScheduledTaskSpec::Task { task_payload_json } => {
                assert!(auto_approval_reap_payload_matches(&task_payload_json));
                assert_eq!(
                    auto_approval_reap_payload_delay_secs(&task_payload_json),
                    300
                );
            }
            _ => panic!("expected Task target"),
        }
        // Exactly one canonical auto-approval reaper row exists.
        let rows = store.list_tasks(DEFAULT_TENANT_ID, false).await.expect("list");
        let reaper_rows: Vec<_> =
            rows.iter().filter(|t| t.id == AUTO_APPROVAL_REAP_TASK_ID).collect();
        assert_eq!(reaper_rows.len(), 1);
        // The two reapers coexist without clobbering each other.
        assert!(ensure_audit_log_reap_seeded(&pool, 90).await.expect("audit seed"));
        assert!(
            store
                .get_task(DEFAULT_TENANT_ID, AUTO_APPROVAL_REAP_TASK_ID)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .get_task(DEFAULT_TENANT_ID, AUDIT_LOG_REAP_TASK_ID)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn auto_approval_payload_helpers_round_trip() {
        let p = auto_approval_reap_build_payload(42);
        assert_eq!(p["kind"], AUTO_APPROVAL_REAP_KIND);
        assert!(auto_approval_reap_payload_matches(&p));
        assert_eq!(auto_approval_reap_payload_delay_secs(&p), 42);
        // Non-sentinel / missing field fall back correctly.
        assert!(!auto_approval_reap_payload_matches(
            &serde_json::json!({"kind": "user.task"})
        ));
        assert!(!auto_approval_reap_payload_matches(
            &audit_log_reap_build_payload(90)
        ));
        assert_eq!(
            auto_approval_reap_payload_delay_secs(
                &serde_json::json!({"kind": AUTO_APPROVAL_REAP_KIND})
            ),
            AUTO_APPROVAL_REAP_DEFAULT_DELAY_SECS
        );
    }

    #[tokio::test]
    async fn audit_log_reaper_handler_recognises_sentinel_payload() {
        let (pool, _td) = setup_pool().await;
        let handler = AuditLogReapHandler::new(pool.clone());
        let task = ScheduledTask {
            id: "stk".into(),
            tenant_id: DEFAULT_TENANT_ID.into(),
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
        };
        let run = ScheduledTaskRun {
            id: "run".into(),
            scheduled_task_id: "stk".into(),
            tenant_id: DEFAULT_TENANT_ID.into(),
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
    async fn audit_log_reaper_handler_passes_through_non_sentinel_payload() {
        let (pool, _td) = setup_pool().await;
        let handler = AuditLogReapHandler::new(pool.clone());
        let task = ScheduledTask {
            id: "stk".into(),
            tenant_id: DEFAULT_TENANT_ID.into(),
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
        };
        let run = ScheduledTaskRun {
            id: "run".into(),
            scheduled_task_id: "stk".into(),
            tenant_id: DEFAULT_TENANT_ID.into(),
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
