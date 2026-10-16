// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a session's **own** `ah agent monitor` is attached — the question
//! the LLM API proxy asks before it bootstraps one
//! (`specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
//! bootstrap", milestone M9).
//!
//! ## Whose reader counts
//!
//! A monitor counts as attached to session *S* only when it delivers into
//! *S*'s agent: it streams *S*'s queue **and runs inside *S*** (its
//! `AH_SESSION_ID` names *S*). A supervisor watching a session it launched
//! with `ah agent monitor --session <child>` reads the child's queue into the
//! *supervisor*; if that counted, launching a child and watching it — the
//! guide's own advice — would stop the child's agent from ever getting a
//! monitor of its own. So only a session's own reader records presence, and
//! that decision is the reader's (`ah agent monitor`), made before it calls
//! [`MonitorPresence::heartbeat`].
//!
//! ## Where presence lives
//!
//! In the reader-cursor table migration 0004 added for hook-mediated readers
//! (`agent_session_reader_cursors`), under reader [`MONITOR_READER`]. A
//! stream reader keeps its working position in memory, so its row is a
//! record rather than a cursor anything drains from: `last_id` is the
//! furthest event the session's own monitor has written out, and
//! `updated_at` is its heartbeat. Reusing the table keeps presence in the
//! same file, the same tenancy key `(org_id, session_id, reader)`, and needs
//! no schema change.
//!
//! ## Liveness
//!
//! A monitor refreshes its row every [`MONITOR_PRESENCE_HEARTBEAT`] and
//! withdraws it when it exits. A monitor that is killed — the harness
//! stopping its tool, the agent exiting — cannot withdraw, so a row older
//! than [`MONITOR_PRESENCE_TTL`] counts as absent. The TTL is several
//! heartbeats long, so a reader stalled on one slow database write is not
//! mistaken for a dead one.

use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use crate::agent_event::EventId;
use crate::agent_event_queue::QueueError;

/// The reader name a session's own `ah agent monitor` records its presence
/// under in `agent_session_reader_cursors`.
pub const MONITOR_READER: &str = "monitor";

/// How often an attached monitor refreshes its presence.
pub const MONITOR_PRESENCE_HEARTBEAT: Duration = Duration::from_secs(5);

/// How long a presence row stays fresh without a heartbeat. Six heartbeats:
/// a reader whose database write is held up behind the busy timeout is still
/// alive.
pub const MONITOR_PRESENCE_TTL: Duration = Duration::from_secs(30);

/// Read and write a session's monitor presence.
#[derive(Debug, Clone)]
pub struct MonitorPresence {
    pool: SqlitePool,
}

impl MonitorPresence {
    /// Presence in the daemon database behind `pool`. The pool needs the
    /// notification schema through migration 0004.
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// Presence in the daemon database at `database`, opened **read-only**
    /// for a caller that only asks [`Self::attached`] — the LLM API proxy,
    /// which owns no part of that database. It never creates the file and
    /// never migrates it: a missing database is an error the caller reports,
    /// not an empty one that would answer "nothing attached" forever.
    pub async fn open_read_only(database: &Path) -> Result<Self, QueueError> {
        let options = SqliteConnectOptions::new()
            .filename(database)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(Duration::from_secs(2));
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(options).await?;
        Ok(Self { pool })
    }

    /// Record that the session's own monitor is alive at `now`, having
    /// written out events up to `position`. The position only moves forward:
    /// two monitors of one session (one restarted with `--since`, say) leave
    /// the furthest of the two.
    pub async fn heartbeat(
        &self,
        org_id: &str,
        session_id: &str,
        position: EventId,
        now: DateTime<Utc>,
    ) -> Result<(), QueueError> {
        sqlx::query(
            "INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET \
             last_id = MAX(last_id, excluded.last_id), updated_at = excluded.updated_at",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(MONITOR_READER)
        .bind(i64::try_from(position).unwrap_or(i64::MAX))
        .bind(now.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Withdraw the session's monitor presence, when that monitor exits. If a
    /// second monitor of the same session is still running, its next
    /// heartbeat restores the row.
    pub async fn withdraw(&self, org_id: &str, session_id: &str) -> Result<(), QueueError> {
        sqlx::query(
            "DELETE FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(MONITOR_READER)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether the session's own monitor has a heartbeat younger than
    /// [`MONITOR_PRESENCE_TTL`] at `now`. A row whose timestamp does not
    /// parse is treated as absent — it cannot prove a live reader.
    pub async fn attached(
        &self,
        org_id: &str,
        session_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, QueueError> {
        let updated_at: Option<String> = sqlx::query_scalar(
            "SELECT updated_at FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(MONITOR_READER)
        .fetch_optional(&self.pool)
        .await?;
        let Some(updated_at) = updated_at else {
            return Ok(false);
        };
        let Ok(updated_at) = DateTime::parse_from_rfc3339(&updated_at) else {
            return Ok(false);
        };
        let age = now.signed_duration_since(updated_at.with_timezone(&Utc));
        let ttl = chrono::Duration::from_std(MONITOR_PRESENCE_TTL).unwrap_or(chrono::Duration::MAX);
        // A heartbeat from the future (clock skew between writers) is fresh.
        Ok(age <= ttl)
    }
}
