// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorded state of each workspace's spend circuit breaker
//! (`specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker";
//! milestone M6 of `milestones/2026-10-22-Spend-Circuit-Breakers.milestones.org`).
//!
//! Backs `workspace_breaker_states` (migration
//! `20261123000100_workspace_breaker_states`). A workspace configured by a
//! Workspace Template has a breaker over two calendar windows, `daily` and
//! `monthly`; the server measures it from the spend ledger whenever it
//! weighs work for the workspace, and records here the state each window
//! instance (each **window epoch**, one row per `window_start_ms`) is in:
//! `unlimited` (no ceiling for that window), `armed` or `tripped`.
//!
//! Only a **transition** writes. The first measurement of an epoch inserts
//! its row, and a later one that finds the window in another state updates
//! it, each guarded so that of two concurrent measurements exactly one
//! reports the change ([`WorkspaceBreakerStore::record`] returns `true` for
//! it alone). A measurement in the same state writes nothing, so the trip of
//! an epoch is recorded once however many dispatches observe it, and the next
//! epoch starts with a row of its own. This is the one recorded state the
//! Org-Chart view and the trip escalation (milestones M7 and M8) read.
//!
//! Within one epoch spend only grows, so a `tripped` window returns to
//! `armed` only when a `spend.approve` holder raised its ceiling; a later
//! trip of that epoch is a new transition.

use ah_domain_types::spend::SpendWindowKind;
use sqlx::{AnyPool, Row};

use crate::dialect::portable;
use crate::{Error, Result};

/// The state one window of a workspace breaker is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorkspaceBreakerState {
    /// The window has no ceiling: nothing can trip it.
    Unlimited,
    /// The window has a ceiling and its spend has not reached it.
    Armed,
    /// The window's spend reached its ceiling.
    Tripped,
}

impl WorkspaceBreakerState {
    /// The stored spelling (`unlimited`, `armed`, `tripped`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unlimited => "unlimited",
            Self::Armed => "armed",
            Self::Tripped => "tripped",
        }
    }

    /// Parse the stored spelling; `None` for anything else.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "unlimited" => Some(Self::Unlimited),
            "armed" => Some(Self::Armed),
            "tripped" => Some(Self::Tripped),
            _ => None,
        }
    }
}

/// One measurement of one window of a workspace breaker, as recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceBreakerReading {
    /// The organization.
    pub org_id: String,
    /// The workspace, by its catalog identity (`ws_<ULID>`).
    pub workspace_uid: String,
    /// `daily` or `monthly`.
    pub window_kind: SpendWindowKind,
    /// The start of the window instance (the epoch), Unix milliseconds.
    pub window_start_ms: i64,
    /// The state measured.
    pub state: WorkspaceBreakerState,
    /// The ceiling in force (configured plus approved top-ups),
    /// microdollars; `None` for an `unlimited` window.
    pub ceiling_microdollars: Option<u64>,
    /// The window's spend measured, microdollars.
    pub spent_microdollars: u64,
    /// When it was measured, Unix milliseconds.
    pub measured_at_ms: i64,
}

/// A recorded window state: the reading of its last transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceBreakerRecord {
    /// The reading that moved the window into its state; its
    /// `measured_at_ms` is when the transition was recorded.
    pub reading: WorkspaceBreakerReading,
}

/// Store over `workspace_breaker_states`.
#[derive(Debug, Clone, Copy)]
pub struct WorkspaceBreakerStore<'a> {
    pool: &'a AnyPool,
}

const COLUMNS: &str = "org_id, workspace_uid, window_kind, window_start_ms, state, \
                       ceiling_microdollars, spent_microdollars, transitioned_at_ms";

fn column_amount(name: &str, value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| Error::generic(format!("workspace breaker {name} {value} does not fit")))
}

fn stored_amount(row: &sqlx::any::AnyRow, column: &str) -> Result<Option<u64>> {
    let value: Option<i64> = row.try_get(column)?;
    value
        .map(|value| {
            u64::try_from(value).map_err(|_| {
                Error::generic(format!(
                    "workspace breaker column {column} holds a negative value {value}"
                ))
            })
        })
        .transpose()
}

fn record_row(row: &sqlx::any::AnyRow) -> Result<WorkspaceBreakerRecord> {
    let window_kind: String = row.try_get("window_kind")?;
    let state: String = row.try_get("state")?;
    Ok(WorkspaceBreakerRecord {
        reading: WorkspaceBreakerReading {
            org_id: row.try_get("org_id")?,
            workspace_uid: row.try_get("workspace_uid")?,
            window_kind: SpendWindowKind::parse(&window_kind).ok_or_else(|| {
                Error::generic(format!("unknown breaker window kind {window_kind:?}"))
            })?,
            window_start_ms: row.try_get("window_start_ms")?,
            state: WorkspaceBreakerState::parse(&state)
                .ok_or_else(|| Error::generic(format!("unknown breaker state {state:?}")))?,
            ceiling_microdollars: stored_amount(row, "ceiling_microdollars")?,
            spent_microdollars: stored_amount(row, "spent_microdollars")?.unwrap_or(0),
            measured_at_ms: row.try_get("transitioned_at_ms")?,
        },
    })
}

impl<'a> WorkspaceBreakerStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record `reading` if it is a transition of its window epoch (module
    /// docs): the epoch's first measurement, or one whose state differs from
    /// the recorded one. Returns `true` only for the call that wrote the
    /// transition; a measurement in the recorded state writes nothing.
    ///
    /// Each write is one guarded statement, so two concurrent measurements
    /// of the same transition cannot both report it.
    pub async fn record(&self, reading: &WorkspaceBreakerReading) -> Result<bool> {
        if !matches!(
            reading.window_kind,
            SpendWindowKind::Daily | SpendWindowKind::Monthly
        ) {
            return Err(Error::generic(format!(
                "a workspace breaker has daily and monthly windows, not {}",
                reading.window_kind.as_str()
            )));
        }
        if reading.org_id.is_empty() || reading.workspace_uid.is_empty() {
            return Err(Error::generic(
                "a workspace breaker reading needs an organization and a workspace",
            ));
        }
        let ceiling = reading
            .ceiling_microdollars
            .map(|value| column_amount("ceiling", value))
            .transpose()?;
        let spent = column_amount("spend", reading.spent_microdollars)?;

        let insert = portable(
            self.pool,
            "INSERT INTO workspace_breaker_states \
             (org_id, workspace_uid, window_kind, window_start_ms, state, \
              ceiling_microdollars, spent_microdollars, transitioned_at_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, workspace_uid, window_kind, window_start_ms) DO NOTHING",
        )
        .await?;
        let inserted = sqlx::query(&insert)
            .bind(reading.org_id.as_str())
            .bind(reading.workspace_uid.as_str())
            .bind(reading.window_kind.as_str())
            .bind(reading.window_start_ms)
            .bind(reading.state.as_str())
            .bind(ceiling)
            .bind(spent)
            .bind(reading.measured_at_ms)
            .execute(self.pool)
            .await?;
        if inserted.rows_affected() > 0 {
            return Ok(true);
        }

        let update = portable(
            self.pool,
            "UPDATE workspace_breaker_states SET state = ?, ceiling_microdollars = ?, \
             spent_microdollars = ?, transitioned_at_ms = ? \
             WHERE org_id = ? AND workspace_uid = ? AND window_kind = ? \
             AND window_start_ms = ? AND state <> ?",
        )
        .await?;
        let updated = sqlx::query(&update)
            .bind(reading.state.as_str())
            .bind(ceiling)
            .bind(spent)
            .bind(reading.measured_at_ms)
            .bind(reading.org_id.as_str())
            .bind(reading.workspace_uid.as_str())
            .bind(reading.window_kind.as_str())
            .bind(reading.window_start_ms)
            .bind(reading.state.as_str())
            .execute(self.pool)
            .await?;
        Ok(updated.rows_affected() > 0)
    }

    /// The recorded state of the window epoch of `window_kind` starting at
    /// `window_start_ms`; `None` when no measurement of that epoch was
    /// recorded.
    pub async fn get(
        &self,
        org_id: &str,
        workspace_uid: &str,
        window_kind: SpendWindowKind,
        window_start_ms: i64,
    ) -> Result<Option<WorkspaceBreakerRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLUMNS} FROM workspace_breaker_states \
                 WHERE org_id = ? AND workspace_uid = ? AND window_kind = ? \
                 AND window_start_ms = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(workspace_uid)
            .bind(window_kind.as_str())
            .bind(window_start_ms)
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(record_row).transpose()
    }

    /// Every recorded window epoch of the workspace, oldest first (by window
    /// start, `daily` before `monthly` at the same start).
    pub async fn list(
        &self,
        org_id: &str,
        workspace_uid: &str,
    ) -> Result<Vec<WorkspaceBreakerRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLUMNS} FROM workspace_breaker_states \
                 WHERE org_id = ? AND workspace_uid = ? \
                 ORDER BY window_start_ms, window_kind"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).bind(workspace_uid).fetch_all(self.pool).await?;
        rows.iter().map(record_row).collect()
    }

    /// Every window epoch, of every organization and workspace, whose
    /// recorded state is `tripped` and which starts at or after
    /// `min_window_start_ms`, ordered by organization, workspace, window
    /// start and window. The trip escalation of Spend Circuit-Breakers M7
    /// reads the trips of the current windows with it (a caller passes the
    /// start of the current month, which no current daily or monthly epoch
    /// precedes), so the epochs of past windows, which stay `tripped`
    /// forever, are not read.
    pub async fn list_tripped_since(
        &self,
        min_window_start_ms: i64,
    ) -> Result<Vec<WorkspaceBreakerRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLUMNS} FROM workspace_breaker_states \
                 WHERE state = ? AND window_start_ms >= ? \
                 ORDER BY org_id, workspace_uid, window_start_ms, window_kind"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(WorkspaceBreakerState::Tripped.as_str())
            .bind(min_window_start_ms)
            .fetch_all(self.pool)
            .await?;
        rows.iter().map(record_row).collect()
    }
}
