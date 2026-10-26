// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-local command journal — Durable-Execution-State-and-HA M5 (§4).
//!
//! A **result cache** only helps when the executor lives long enough to persist
//! the result; a crash can occur *after* an irreversible side effect but
//! *before* the result is written, and redelivery then cannot tell whether the
//! effect happened. So a **non-idempotent** command is tracked in a durable
//! **executor-local journal** over the `executor_command_journal` table, with
//! states:
//!
//! ```text
//! received → started → succeeded | failed | outcome_unknown
//! ```
//!
//! - The executor records `received` then `started` BEFORE running the side
//!   effect; it records `succeeded`/`failed` with the result AFTER.
//! - On restart, any non-idempotent command still in `started` is moved to
//!   **`outcome_unknown`** and is **never auto-re-executed** — resolution needs
//!   a command-specific status probe, reconciliation, compensation, or operator
//!   action. (`commands.state` carries `outcome_unknown` to surface it
//!   upstream.)
//! - Redelivery of a **completed** non-idempotent command returns the stored
//!   result (it does not re-run the side effect).
//! - **Idempotent** commands use the journal as a plain result cache: they may
//!   retry normally, and a completed entry short-circuits a re-run.
//!
//! The journal is a durable DB row in the executor-local database, so it
//! survives a process restart (the in-memory "result map" would not).

use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;

/// Journal state of a command on the executor (`executor_command_journal.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalState {
    /// The command was received; the side effect has not started.
    Received,
    /// The side effect has started; on a crash this becomes `OutcomeUnknown`.
    Started,
    Succeeded,
    Failed,
    /// A crash was observed in `started`: the side effect may or may not have
    /// completed; never auto-re-executed.
    OutcomeUnknown,
}

impl JournalState {
    pub fn as_str(&self) -> &'static str {
        match self {
            JournalState::Received => "received",
            JournalState::Started => "started",
            JournalState::Succeeded => "succeeded",
            JournalState::Failed => "failed",
            JournalState::OutcomeUnknown => "outcome_unknown",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        Some(match s {
            "received" => JournalState::Received,
            "started" => JournalState::Started,
            "succeeded" => JournalState::Succeeded,
            "failed" => JournalState::Failed,
            "outcome_unknown" => JournalState::OutcomeUnknown,
            _ => return None,
        })
    }

    pub fn is_completed(&self) -> bool {
        matches!(
            self,
            JournalState::Succeeded | JournalState::Failed | JournalState::OutcomeUnknown
        )
    }
}

/// A journal entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    pub command_id: String,
    pub idempotent: bool,
    pub state: JournalState,
    pub result: Option<String>,
}

/// What the executor should do with a (re)delivered command after consulting the
/// journal (the decision an executor's dispatch loop makes BEFORE running a side
/// effect).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryDecision {
    /// First sight (or an idempotent retry): run the side effect. The journal has
    /// recorded `received`.
    Execute,
    /// A completed command is being redelivered: return the stored result; do
    /// NOT re-run.
    ReturnStored(JournalState, Option<String>),
    /// A non-idempotent command observed mid-flight (`started`) — i.e. a
    /// redelivery while a previous attempt is/was running. Report
    /// `outcome_unknown`; never re-execute.
    OutcomeUnknown(Option<String>),
}

/// Errors specific to the journal store.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
}

/// Result alias.
pub type JournalResult<T> = std::result::Result<T, JournalError>;

/// Durable executor-local command journal over `executor_command_journal`.
pub struct CommandJournalStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> CommandJournalStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// **Restart recovery (§4).** Move every non-idempotent command still in
    /// `started` to `outcome_unknown` — a crash was observed mid-side-effect.
    /// Idempotent commands left in `started` are reset to `received` so they may
    /// retry normally. Run ONCE at executor startup before serving. Returns the
    /// number of entries that became `outcome_unknown`.
    pub async fn recover_on_restart(&self) -> JournalResult<u64> {
        let now = db_now(self.pool).await?;
        // Non-idempotent started → outcome_unknown (never auto-re-executed).
        let unknown_sql = portable(
            self.pool,
            r#"
            UPDATE executor_command_journal
               SET state = 'outcome_unknown', updated_at = ?
             WHERE state = 'started' AND idempotent = 0
            "#,
        )
        .await?;
        let unknown =
            sqlx::query(&unknown_sql).bind(&now).execute(self.pool).await?.rows_affected();
        // Idempotent started → received (safe to retry from scratch).
        let reset_sql = portable(
            self.pool,
            r#"
            UPDATE executor_command_journal
               SET state = 'received', updated_at = ?
             WHERE state = 'started' AND idempotent = 1
            "#,
        )
        .await?;
        sqlx::query(&reset_sql).bind(&now).execute(self.pool).await?;
        if unknown > 0 {
            tracing::warn!(
                component = "command-journal",
                count = unknown,
                "M5: non-idempotent commands found in `started` after restart → outcome_unknown (NOT auto-re-executed)"
            );
        }
        Ok(unknown)
    }

    /// **The dispatch-loop gate (§4).** Consult the journal for a (re)delivered
    /// command and decide whether to run it. On first sight this inserts a
    /// `received` row and returns [`DeliveryDecision::Execute`]. On a completed
    /// entry it returns the stored result. On a non-idempotent entry observed in
    /// `started` (an in-flight redelivery) it returns
    /// [`DeliveryDecision::OutcomeUnknown`]. An idempotent `received`/`started`
    /// re-delivery returns `Execute` (retry normally).
    pub async fn begin_or_dedupe(
        &self,
        command_id: &str,
        idempotent: bool,
    ) -> JournalResult<DeliveryDecision> {
        if let Some(entry) = self.get(command_id).await? {
            if entry.state.is_completed() {
                if matches!(entry.state, JournalState::OutcomeUnknown) {
                    return Ok(DeliveryDecision::OutcomeUnknown(entry.result));
                }
                return Ok(DeliveryDecision::ReturnStored(entry.state, entry.result));
            }
            // In-flight (received/started).
            if !entry.idempotent && matches!(entry.state, JournalState::Started) {
                // A non-idempotent command redelivered while a prior attempt was
                // already mid-side-effect: never re-execute.
                return Ok(DeliveryDecision::OutcomeUnknown(entry.result));
            }
            // received (either kind) or an idempotent started → run/retry.
            return Ok(DeliveryDecision::Execute);
        }
        // First sight: record `received` then signal Execute.
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO executor_command_journal
                (command_id, idempotent, state, result, created_at, updated_at)
            VALUES (?, ?, 'received', NULL, ?, ?)
            ON CONFLICT(command_id) DO NOTHING
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(command_id)
            .bind(i64::from(idempotent))
            .bind(&now)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(DeliveryDecision::Execute)
    }

    /// Transition `received → started` BEFORE the side effect runs. A crash
    /// after this point (before [`mark_succeeded`](Self::mark_succeeded) /
    /// [`mark_failed`](Self::mark_failed)) is what [`recover_on_restart`] turns
    /// into `outcome_unknown` for a non-idempotent command.
    pub async fn mark_started(&self, command_id: &str) -> JournalResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            "UPDATE executor_command_journal SET state = 'started', updated_at = ? WHERE command_id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(&now).bind(command_id).execute(self.pool).await?;
        Ok(())
    }

    /// Claim the side effect of a `received` command: the atomic
    /// `received → started` transition. Returns `true` for exactly one of any
    /// number of concurrent deliveries of `command_id`; every other one gets
    /// `false` and must not run the side effect.
    ///
    /// [`begin_or_dedupe`](Self::begin_or_dedupe) answers `Execute` to every
    /// delivery that reads the entry while it is still `received` (including
    /// a second delivery racing the first's insert), so it does not by itself
    /// keep two concurrent deliveries of one non-idempotent command from both
    /// running it; this conditional update does. Like
    /// [`mark_started`](Self::mark_started), it commits before the side effect
    /// runs.
    pub async fn claim_started(&self, command_id: &str) -> JournalResult<bool> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            "UPDATE executor_command_journal SET state = 'started', updated_at = ? \
             WHERE command_id = ? AND state = 'received'",
        )
        .await?;
        let claimed = sqlx::query(&sql)
            .bind(&now)
            .bind(command_id)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(claimed == 1)
    }

    /// Transition to `succeeded` with the stored result (returned on redelivery).
    pub async fn mark_succeeded(
        &self,
        command_id: &str,
        result: Option<&str>,
    ) -> JournalResult<()> {
        self.set_terminal(command_id, JournalState::Succeeded, result).await
    }

    /// Transition to `failed` with the stored result.
    pub async fn mark_failed(&self, command_id: &str, result: Option<&str>) -> JournalResult<()> {
        self.set_terminal(command_id, JournalState::Failed, result).await
    }

    async fn set_terminal(
        &self,
        command_id: &str,
        state: JournalState,
        result: Option<&str>,
    ) -> JournalResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            "UPDATE executor_command_journal SET state = ?, result = ?, updated_at = ? WHERE command_id = ?",
        )
        .await?;
        sqlx::query(&sql)
            .bind(state.as_str())
            .bind(result)
            .bind(&now)
            .bind(command_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Read a journal entry.
    pub async fn get(&self, command_id: &str) -> JournalResult<Option<JournalEntry>> {
        let sql = portable(
            self.pool,
            "SELECT command_id, idempotent, state, result FROM executor_command_journal WHERE command_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(command_id).fetch_optional(self.pool).await?;
        match row {
            None => Ok(None),
            Some(row) => Ok(Some(JournalEntry {
                command_id: row.try_get("command_id")?,
                idempotent: row.try_get::<i64, _>("idempotent")? != 0,
                state: JournalState::from_str(&row.try_get::<String, _>("state")?)
                    .unwrap_or(JournalState::Received),
                result: row.try_get("result")?,
            })),
        }
    }

    /// Retention purge: drop journal entries older than `retention_secs` since
    /// `updated_at` (§4 "Retention" of dedupe records). Returns the count.
    pub async fn purge_retained(&self, retention_secs: i64) -> JournalResult<u64> {
        let cutoff = crate::db_time::db_now_plus(self.pool, -retention_secs).await?;
        let sql = portable(
            self.pool,
            r#"
            DELETE FROM executor_command_journal
             WHERE updated_at < ?
               AND state IN ('succeeded','failed','outcome_unknown')
            "#,
        )
        .await?;
        let affected = sqlx::query(&sql).bind(&cutoff).execute(self.pool).await?.rows_affected();
        Ok(affected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;

    #[tokio::test]
    async fn non_idempotent_redelivery_returns_stored_result() {
        let db = Database::open_in_memory().await.unwrap();
        let j = CommandJournalStore::new(db.pool());
        // First delivery: execute.
        assert_eq!(
            j.begin_or_dedupe("c1", false).await.unwrap(),
            DeliveryDecision::Execute
        );
        j.mark_started("c1").await.unwrap();
        j.mark_succeeded("c1", Some(r#"{"out":"done"}"#)).await.unwrap();
        // Redelivery returns the stored result, not Execute.
        match j.begin_or_dedupe("c1", false).await.unwrap() {
            DeliveryDecision::ReturnStored(JournalState::Succeeded, Some(r)) => {
                assert_eq!(r, r#"{"out":"done"}"#);
            }
            other => panic!("expected stored result, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn crash_in_started_reports_outcome_unknown_and_no_reexec() {
        let db = Database::open_in_memory().await.unwrap();
        // First "process lifetime": receive + start, then crash (no terminal).
        {
            let j = CommandJournalStore::new(db.pool());
            assert_eq!(
                j.begin_or_dedupe("c2", false).await.unwrap(),
                DeliveryDecision::Execute
            );
            j.mark_started("c2").await.unwrap();
            // simulate crash here — side effect may have happened.
        }
        // Restart recovery on the SAME durable DB.
        let j = CommandJournalStore::new(db.pool());
        let n = j.recover_on_restart().await.unwrap();
        assert_eq!(
            n, 1,
            "the started non-idempotent command became outcome_unknown"
        );
        // A redelivery now reports outcome_unknown and NEVER Execute.
        match j.begin_or_dedupe("c2", false).await.unwrap() {
            DeliveryDecision::OutcomeUnknown(_) => {}
            other => panic!("expected outcome_unknown, got {other:?}"),
        }
        assert_eq!(
            j.get("c2").await.unwrap().unwrap().state,
            JournalState::OutcomeUnknown
        );
    }

    /// Two deliveries that both read the entry as `received` are both told
    /// `Execute`; the claim lets exactly one of them run the side effect.
    #[tokio::test]
    async fn only_one_of_two_racing_deliveries_claims_the_side_effect() {
        let db = Database::open_in_memory().await.unwrap();
        let j = CommandJournalStore::new(db.pool());
        assert_eq!(
            j.begin_or_dedupe("c4", false).await.unwrap(),
            DeliveryDecision::Execute
        );
        assert_eq!(
            j.begin_or_dedupe("c4", false).await.unwrap(),
            DeliveryDecision::Execute,
            "a second delivery that reads `received` is told Execute too"
        );
        assert!(j.claim_started("c4").await.unwrap(), "the first claim wins");
        assert!(
            !j.claim_started("c4").await.unwrap(),
            "the second claim finds it started"
        );
        assert!(
            !j.claim_started("absent").await.unwrap(),
            "nothing to claim"
        );
        j.mark_succeeded("c4", Some("{}")).await.unwrap();
        assert!(
            !j.claim_started("c4").await.unwrap(),
            "a completed command is never claimed again"
        );
    }

    #[tokio::test]
    async fn idempotent_started_resets_to_received_on_restart() {
        let db = Database::open_in_memory().await.unwrap();
        {
            let j = CommandJournalStore::new(db.pool());
            j.begin_or_dedupe("c3", true).await.unwrap();
            j.mark_started("c3").await.unwrap();
        }
        let j = CommandJournalStore::new(db.pool());
        assert_eq!(j.recover_on_restart().await.unwrap(), 0);
        // Idempotent command may retry: begin returns Execute.
        assert_eq!(
            j.begin_or_dedupe("c3", true).await.unwrap(),
            DeliveryDecision::Execute
        );
    }
}
