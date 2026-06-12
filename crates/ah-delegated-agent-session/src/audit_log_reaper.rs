// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! F.13 cost-budget / audit-log daily reaper entry point.
//!
//! [`DelegatedAgentsStore::prune_audit_log_for_retention`] (Phase F.13
//! integration) prunes per-agent audit-log rows past
//! `audit_retention_days`.  This module is a thin wrapper that lets a
//! Phase S scheduled task drive the reaper across an entire tenant on
//! a daily cron without each handler having to know about the
//! underlying SQL helper.
//!
//! The reaper is registered as a system-level scheduled task by the
//! REST server at startup (see [`crate::audit_log_reaper`] usage in
//! `ah-rest-server::server`).  The Phase S
//! [`ah_scheduled_tasks_runtime::RestFireDispatcher`] recognises the
//! `system.audit_log_reap` sentinel payload and calls
//! [`run_for_tenant`] in-process instead of POSTing to
//! `/api/v1/tasks` -- system tasks have no workspace target.
//!
//! Cross-reference:
//! - `specs/Public/Delegated-Agent-Layer.milestones.org` §F.13 — the
//!   daily cron wiring this module ships.
//! - `specs/Public/Scheduled-Tasks.milestones.org` §S.8 — the
//!   system-task dispatch convention this module follows.

use crate::error::SessionError;
use ah_local_db::{DelegatedAgentsStore, ListAgentsFilter};
use chrono::{DateTime, Utc};
use sqlx::AnyPool;

/// Sentinel `kind` field that identifies the daily audit-log reaper
/// task in a `ScheduledTaskSpec::Task { task_payload_json }` payload.
///
/// The Phase S `RestFireDispatcher` matches against this constant
/// before falling back to the regular `POST /api/v1/tasks` dispatch.
pub const AUDIT_LOG_REAP_KIND: &str = "system.audit_log_reap";

/// Default retention window applied when the scheduled task does not
/// override it via the `retention_days` payload field.  Matches the
/// per-agent `audit_retention_days` default; the store-level helper
/// reads each agent's own value so this constant is only used by the
/// scheduled-task seeding path.
pub const DEFAULT_RETENTION_DAYS: u32 = 90;

/// Stable name for the seeded scheduled-task row.  The REST server's
/// startup hook uses this to detect "already seeded" so restarting
/// the daemon does not insert duplicates.
pub const SCHEDULED_TASK_NAME: &str = "system.audit_log_reap.daily";

/// Stable id for the seeded scheduled-task row.  Using a fixed,
/// reserved id (rather than a freshly-allocated UUID on every boot)
/// keeps the row identifiable across restarts even when the
/// `(tenant_id, name)` uniqueness check is bypassed (e.g. integration
/// tests that wipe the table between runs).
pub const SCHEDULED_TASK_ID: &str = "system-audit-log-reap-daily";

/// Build the canonical `task_payload_json` blob for the audit-log
/// reaper.  Carries the [`AUDIT_LOG_REAP_KIND`] sentinel plus the
/// caller-chosen retention window.
///
/// The Phase S
/// [`ah_scheduled_tasks_runtime::fire_dispatcher::RestFireDispatcher`]
/// inspects the `kind` field on each fire and dispatches matching rows
/// in-process via [`run_for_tenant`] instead of POSTing to the regular
/// task endpoint.
pub fn build_payload(retention_days: u32) -> serde_json::Value {
    serde_json::json!({
        "kind": AUDIT_LOG_REAP_KIND,
        "retention_days": retention_days,
    })
}

/// Returns true when `payload` carries the [`AUDIT_LOG_REAP_KIND`]
/// sentinel.  Used by the Phase S dispatcher to decide whether to
/// short-circuit the REST round-trip.
pub fn payload_matches(payload: &serde_json::Value) -> bool {
    payload
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .map(|s| s == AUDIT_LOG_REAP_KIND)
        .unwrap_or(false)
}

/// Extract the `retention_days` field from a sentinel payload,
/// falling back to [`DEFAULT_RETENTION_DAYS`] when the field is absent
/// or malformed.
pub fn payload_retention_days(payload: &serde_json::Value) -> u32 {
    payload
        .get("retention_days")
        .and_then(serde_json::Value::as_u64)
        .map(|n| n.min(u32::MAX as u64) as u32)
        .unwrap_or(DEFAULT_RETENTION_DAYS)
}

/// Aggregated counts returned by [`run_for_tenant`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReaperSweepStats {
    /// Number of agents the reaper visited in this sweep.
    pub agents_visited: usize,
    /// Total rows deleted across every agent (FullTrace + Detailed).
    pub rows_deleted: u64,
    /// Total rows whose payload was replaced with `{"redacted": true}`
    /// (Summary profile).
    pub rows_redacted: u64,
    /// Per-agent errors that were skipped without aborting the sweep.
    /// The reaper logs each error via `tracing::warn` and continues
    /// onto the next agent — a single corrupted row should not block
    /// the entire tenant's retention pass.
    pub errors: usize,
}

/// Run a single retention sweep for every agent owned by `tenant_id`.
///
/// The `_retention_days` argument is plumbed through from the
/// scheduled-task payload for forward-compatibility but is not used
/// directly: the store-layer helper
/// [`DelegatedAgentsStore::prune_audit_log_for_retention`] reads the
/// per-agent `audit_retention_days` column.  Passing the override
/// here lets future iterations swap to a tenant-wide value without
/// changing the call site.
///
/// Returns aggregate counts; per-agent errors are logged but do not
/// abort the sweep.  A failure that bubbles out (e.g. listing the
/// agent set itself) surfaces as [`SessionError::Storage`].
pub async fn run_for_tenant(
    pool: &AnyPool,
    tenant_id: &str,
    _retention_days: u32,
    now: DateTime<Utc>,
) -> Result<ReaperSweepStats, SessionError> {
    let store = DelegatedAgentsStore::new(pool);
    let filter = ListAgentsFilter {
        tenant_id: tenant_id.to_string(),
        workspace_id: None,
        status: None,
        include_revoked: true,
    };
    let agents = store
        .list_agents(&filter)
        .await
        .map_err(|e| SessionError::Store(format!("audit-log reaper list_agents: {e}")))?;
    let mut stats = ReaperSweepStats {
        agents_visited: agents.len(),
        ..Default::default()
    };
    for agent in agents {
        match store.prune_audit_log_for_retention(&agent.id, tenant_id, now).await {
            Ok((deleted, redacted)) => {
                stats.rows_deleted += deleted;
                stats.rows_redacted += redacted;
            }
            Err(err) => {
                tracing::warn!(
                    tenant = %tenant_id,
                    agent = %agent.id,
                    error = %err,
                    "audit-log reaper: per-agent prune failed; continuing"
                );
                stats.errors += 1;
            }
        }
    }
    tracing::debug!(
        tenant = %tenant_id,
        visited = stats.agents_visited,
        deleted = stats.rows_deleted,
        redacted = stats.rows_redacted,
        errors = stats.errors,
        "audit-log reaper sweep complete"
    );
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_payload_carries_kind_and_retention() {
        let p = build_payload(42);
        assert_eq!(p["kind"], AUDIT_LOG_REAP_KIND);
        assert_eq!(p["retention_days"], 42);
    }

    #[test]
    fn payload_matches_recognises_sentinel() {
        assert!(payload_matches(&build_payload(90)));
        assert!(!payload_matches(&serde_json::json!({"kind": "user.task"})));
        assert!(!payload_matches(&serde_json::json!({})));
    }

    #[test]
    fn payload_retention_days_falls_back_to_default() {
        assert_eq!(payload_retention_days(&build_payload(7)), 7);
        assert_eq!(
            payload_retention_days(&serde_json::json!({"kind": AUDIT_LOG_REAP_KIND})),
            DEFAULT_RETENTION_DAYS
        );
        assert_eq!(
            payload_retention_days(&serde_json::json!({})),
            DEFAULT_RETENTION_DAYS
        );
    }
}
