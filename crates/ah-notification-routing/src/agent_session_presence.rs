// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a session's **own** `ah agent notifications` is attached — the question
//! the LLM API proxy asks before it bootstraps one
//! (`specs/Agent-Notification-Channel.md` § "Proxy first-response monitor
//! bootstrap", milestone M9).
//!
//! ## Whose reader counts
//!
//! A monitor counts as attached to session *S* only when it delivers into
//! *S*'s agent: it streams *S*'s queue **and runs inside *S*** (its
//! `AH_SESSION_ID` names *S*). A supervisor watching a session it launched
//! with `ah agent notifications --session <child>` reads the child's queue into the
//! *supervisor*; if that counted, launching a child and watching it — the
//! guide's own advice — would stop the child's agent from ever getting a
//! monitor of its own. So only a session's own reader records presence, and
//! that decision is the reader's (`ah agent notifications`), made before it calls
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
use crate::agent_event_queue::{QueueError, forwarded, unexpected_reply};
use crate::queue_forward::{QueueWrite, QueueWriteForwarder, QueueWriteReply};
use crate::queue_pool::{LockMode, QueuePool, SessionLock, queue_dispatch};

/// A read-only pool on the daemon database at `database` for a process that
/// owns no part of it (the LLM API proxy; RA-M7b): one connection, opened when
/// a read needs it and closed after 5 s idle, so the process holds no
/// descriptor on the file between reads. It never creates the file and never
/// migrates it: a missing database is an error, not an empty one. The process's
/// connect hook keys the daemon's encrypted file (SDS3), as it does for
/// `NotificationStore::open_at_url`.
pub async fn open_read_only_pool(database: &Path) -> Result<SqlitePool, sqlx::Error> {
    let options = SqliteConnectOptions::new()
        .filename(database)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(2));
    let options = crate::store::apply_sqlite_connect_hook(database, options);
    SqlitePoolOptions::new()
        .min_connections(0)
        .max_connections(1)
        .idle_timeout(Some(Duration::from_secs(5)))
        .connect_with(options)
        .await
}

/// The reader name a session's own `ah agent notifications` records its presence
/// under in `agent_session_reader_cursors`.
pub const MONITOR_READER: &str = ah_domain_types::notification_readers::MONITOR_READER;

/// The reader row that keeps the furthest event the session's own monitor
/// has **ever** written out. Unlike the [`MONITOR_READER`] row it survives the
/// monitor's exit ([`MonitorPresence::withdraw`]), so another reader that
/// delivers into the same agent — the Active Proxy note — can skip what the
/// monitor already delivered even after the monitor is gone.
pub const MONITOR_DELIVERED_READER: &str =
    ah_domain_types::notification_readers::MONITOR_DELIVERED_READER;

/// How often an attached monitor refreshes its presence.
pub const MONITOR_PRESENCE_HEARTBEAT: Duration = Duration::from_secs(5);

/// How long a presence row stays fresh without a heartbeat. Six heartbeats:
/// a reader whose database write is held up behind the busy timeout is still
/// alive.
pub const MONITOR_PRESENCE_TTL: Duration = Duration::from_secs(30);

/// Read and write a session's monitor presence.
#[derive(Debug, Clone)]
pub struct MonitorPresence {
    pool: QueuePool,
    /// When set, the three writes go to the daemon that owns the file
    /// ([`crate::queue_forward`]).
    forwarder: Option<std::sync::Arc<dyn QueueWriteForwarder>>,
    /// Whether a forwarded write the daemon could not take is made here
    /// instead (the default), or refused ([`Self::forward_only`]).
    direct_fallback: bool,
}

impl MonitorPresence {
    /// Presence in the queue's database behind `pool`: the daemon's SQLite
    /// file (which needs the notification schema through migration 0004) or
    /// the hub's PostgreSQL ([`QueuePool`]).
    pub fn new(pool: impl Into<QueuePool>) -> Self {
        Self {
            pool: pool.into(),
            forwarder: None,
            direct_fallback: true,
        }
    }

    /// Presence that reaches the database only through `forwarder`, as
    /// [`crate::AgentEventQueue::forward_only`] does for the queue: a write the
    /// daemon cannot take is refused, never made on the daemon database.
    pub fn forward_only(forwarder: std::sync::Arc<dyn QueueWriteForwarder>) -> Self {
        let pool = SqlitePoolOptions::new()
            .min_connections(0)
            .max_connections(1)
            .connect_lazy("sqlite::memory:")
            .expect("an in-memory SQLite URL parses");
        Self {
            pool: QueuePool::Sqlite(pool),
            forwarder: Some(forwarder),
            direct_fallback: false,
        }
    }

    /// Refuse the direct fallback of forward-only presence.
    fn direct_allowed(&self) -> Result<(), QueueError> {
        if self.direct_fallback {
            Ok(())
        } else {
            Err(crate::agent_event_queue::no_direct_route())
        }
    }

    /// Hand [`Self::heartbeat`], [`Self::record_delivery_above`] and
    /// [`Self::withdraw`] to the daemon that owns the database, writing directly
    /// only when it is unavailable ([`crate::queue_forward`]).
    #[must_use]
    pub fn with_forwarder(mut self, forwarder: std::sync::Arc<dyn QueueWriteForwarder>) -> Self {
        self.forwarder = Some(forwarder);
        self
    }

    /// Whether this presence hands its writes to the daemon
    /// ([`Self::with_forwarder`]); asserted by the call sites' tests.
    pub fn has_forwarder(&self) -> bool {
        self.forwarder.is_some()
    }

    /// Presence in the daemon database at `database`, opened **read-only**
    /// for a caller that only asks [`Self::attached`] — the LLM API proxy,
    /// which owns no part of that database. It never creates the file and
    /// never migrates it: a missing database is an error the caller reports,
    /// not an empty one that would answer "nothing attached" forever.
    pub async fn open_read_only(database: &Path) -> Result<Self, QueueError> {
        Ok(Self {
            pool: QueuePool::Sqlite(open_read_only_pool(database).await?),
            forwarder: None,
            direct_fallback: true,
        })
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
        let write = QueueWrite::Heartbeat {
            org_id: org_id.to_string(),
            session_id: session_id.to_string(),
            position,
            now,
        };
        if self.forward_recorded(write, "heartbeat").await? {
            return Ok(());
        }
        self.direct_allowed()?;
        self.heartbeat_directly(org_id, session_id, position, now).await
    }

    /// [`Self::heartbeat`] in this process, whatever the forwarder.
    pub async fn heartbeat_directly(
        &self,
        org_id: &str,
        session_id: &str,
        position: EventId,
        now: DateTime<Utc>,
    ) -> Result<(), QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            sqlx::query(&d.sql(
                "INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET \
             last_id = CASE WHEN excluded.last_id > agent_session_reader_cursors.last_id \
                 THEN excluded.last_id ELSE agent_session_reader_cursors.last_id END, \
             updated_at = excluded.updated_at",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(MONITOR_READER)
            .bind(i64::try_from(position).unwrap_or(i64::MAX))
            .bind(now.to_rfc3339())
            .execute(p)
            .await?;
            sqlx::query(&d.sql(
                "INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET \
             last_id = CASE WHEN excluded.last_id > agent_session_reader_cursors.last_id \
                 THEN excluded.last_id ELSE agent_session_reader_cursors.last_id END, \
             updated_at = excluded.updated_at",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(MONITOR_DELIVERED_READER)
            .bind(i64::try_from(position).unwrap_or(i64::MAX))
            .bind(now.to_rfc3339())
            .execute(p)
            .await?;
            Ok(())
        })
    }

    /// Record, before the session's own monitor writes events out through
    /// `through`, that it is alive and is about to deliver them — and learn,
    /// in the same write transaction, how far the Active Proxy note
    /// (`reader`, the `proxy-inject` reader) has already delivered into the
    /// same agent. The monitor writes only events past that position.
    ///
    /// One write transaction, writes first (so it holds SQLite's writer lock
    /// before it reads), is what makes this exact against the note's claim
    /// (`AgentEventQueue::claim_unless_monitor_attached`), which checks this
    /// record in a write transaction of its own: whichever commits second
    /// sees the other. A claim that won is skipped here; a record that won
    /// refuses the claim. Neither side relies on the heartbeat being fresh,
    /// so a monitor stalled past [`MONITOR_PRESENCE_TTL`] still never writes
    /// an event the note delivered meanwhile.
    pub async fn record_delivery(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        through: EventId,
        now: DateTime<Utc>,
    ) -> Result<EventId, QueueError> {
        self.record_delivery_above(org_id, session_id, &[reader], through, now).await
    }

    /// [`Self::record_delivery`], learning in the same write transaction the
    /// furthest position of **any** of `readers`: every reader that writes
    /// events into the monitor's agent on the substrate's behalf
    /// (`ah_domain_types::tui_inject::AGENT_INJECTING_READERS` — the Active
    /// Proxy note and TUI injection). The monitor writes only events past
    /// that position, so neither of them and the monitor ever deliver one
    /// event twice.
    pub async fn record_delivery_above(
        &self,
        org_id: &str,
        session_id: &str,
        readers: &[&str],
        through: EventId,
        now: DateTime<Utc>,
    ) -> Result<EventId, QueueError> {
        if let Some(forwarder) = &self.forwarder {
            let write = QueueWrite::RecordDelivery {
                org_id: org_id.to_string(),
                session_id: session_id.to_string(),
                readers: readers.iter().map(|reader| (*reader).to_string()).collect(),
                through,
                now,
            };
            if let Some(reply) = forwarded(forwarder.as_ref(), write, None).await? {
                return match reply {
                    QueueWriteReply::Delivered { furthest } => Ok(furthest),
                    other => Err(unexpected_reply("record_delivery", &other)),
                };
            }
        }
        self.direct_allowed()?;
        self.record_delivery_above_directly(org_id, session_id, readers, through, now)
            .await
    }

    /// [`Self::record_delivery_above`] in this process, whatever the forwarder.
    pub async fn record_delivery_above_directly(
        &self,
        org_id: &str,
        session_id: &str,
        readers: &[&str],
        through: EventId,
        now: DateTime<Utc>,
    ) -> Result<EventId, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let through = i64::try_from(through).unwrap_or(i64::MAX);
            let stamp = now.to_rfc3339();
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Exclusive).await?;
            for row in [MONITOR_READER, MONITOR_DELIVERED_READER] {
                sqlx::query(&d.sql(
                    "INSERT INTO agent_session_reader_cursors \
                 (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, session_id, reader) DO UPDATE SET \
                 last_id = CASE WHEN excluded.last_id > agent_session_reader_cursors.last_id \
                 THEN excluded.last_id ELSE agent_session_reader_cursors.last_id END, \
             updated_at = excluded.updated_at",
                ))
                .bind(org_id)
                .bind(session_id)
                .bind(row)
                .bind(through)
                .bind(&stamp)
                .execute(&mut *tx)
                .await?;
            }
            let mut furthest = crate::agent_event::NO_EVENT_SEEN;
            for reader in readers {
                let delivered: Option<i64> = sqlx::query_scalar(&d.sql(
                    "SELECT last_id FROM agent_session_reader_cursors \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
                ))
                .bind(org_id)
                .bind(session_id)
                .bind(*reader)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(last) = delivered.and_then(|last| EventId::try_from(last).ok()) {
                    furthest = furthest.max(last);
                }
            }
            tx.commit().await?;
            Ok(furthest)
        })
    }

    /// Withdraw the session's monitor presence, when that monitor exits. If a
    /// second monitor of the same session is still running, its next
    /// heartbeat restores the row.
    pub async fn withdraw(&self, org_id: &str, session_id: &str) -> Result<(), QueueError> {
        let write = QueueWrite::Withdraw {
            org_id: org_id.to_string(),
            session_id: session_id.to_string(),
        };
        if self.forward_recorded(write, "withdraw").await? {
            return Ok(());
        }
        self.direct_allowed()?;
        self.withdraw_directly(org_id, session_id).await
    }

    /// Whether the daemon performed `write` (a write answered by
    /// [`QueueWriteReply::Recorded`]); `false` means write it directly.
    async fn forward_recorded(
        &self,
        write: QueueWrite,
        operation: &str,
    ) -> Result<bool, QueueError> {
        let Some(forwarder) = &self.forwarder else {
            return Ok(false);
        };
        match forwarded(forwarder.as_ref(), write, None).await? {
            None => Ok(false),
            Some(QueueWriteReply::Recorded) => Ok(true),
            Some(other) => Err(unexpected_reply(operation, &other)),
        }
    }

    /// [`Self::withdraw`] in this process, whatever the forwarder.
    pub async fn withdraw_directly(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> Result<(), QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            sqlx::query(&d.sql(
                "DELETE FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(MONITOR_READER)
            .execute(p)
            .await?;
            Ok(())
        })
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
        queue_dispatch!(&self.pool, |p, d| {
            let updated_at: Option<String> = sqlx::query_scalar(&d.sql(
                "SELECT updated_at FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(MONITOR_READER)
            .fetch_optional(p)
            .await?;
            Ok(updated_at.is_some_and(|updated_at| heartbeat_is_fresh(&updated_at, now)))
        })
    }
}

/// The state of a session's own-monitor presence record at one moment
/// ([`MonitorPresence::observe`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceRecord {
    /// No record: no own monitor ever ran, or the last one withdrew when its
    /// stream ended.
    Absent,
    /// A heartbeat younger than [`MONITOR_PRESENCE_TTL`]: a monitor is
    /// attached.
    Fresh,
    /// A record whose last heartbeat (`updated_at`, as stored) is older than
    /// [`MONITOR_PRESENCE_TTL`], or does not parse: the monitor that wrote it
    /// died without withdrawing.
    Stale {
        /// The record's stored heartbeat stamp. It names the dead monitor's
        /// last sign of life, so one dead monitor is one stale record.
        updated_at: String,
    },
}

/// What [`MonitorPresence::observe`] reads about a session's own monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorObservation {
    /// The presence record.
    pub presence: PresenceRecord,
    /// The furthest event the session's own monitor has ever written out
    /// (the [`MONITOR_DELIVERED_READER`] row), [`crate::agent_event::NO_EVENT_SEEN`]
    /// when it has written none.
    pub delivered: EventId,
}

impl MonitorPresence {
    /// Read the session's own-monitor presence record and how far its
    /// monitors have delivered (`monitor-delivered`), for the proxy's re-arm
    /// of an ended watch (`specs/Agent-Notification-Channel.md` § "Keeping the
    /// monitor armed: proxy re-arm after expiry"): a stale record keys a
    /// re-arm, and the delivered position is its `--since`.
    pub async fn observe(
        &self,
        org_id: &str,
        session_id: &str,
        now: DateTime<Utc>,
    ) -> Result<MonitorObservation, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let rows: Vec<(String, i64, String)> = sqlx::query_as(&d.sql(
                "SELECT reader, last_id, updated_at FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader IN (?, ?)",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(MONITOR_READER)
            .bind(MONITOR_DELIVERED_READER)
            .fetch_all(p)
            .await?;
            let mut observation = MonitorObservation {
                presence: PresenceRecord::Absent,
                delivered: crate::agent_event::NO_EVENT_SEEN,
            };
            for (reader, last_id, updated_at) in rows {
                if reader == MONITOR_READER {
                    observation.presence = if heartbeat_is_fresh(&updated_at, now) {
                        PresenceRecord::Fresh
                    } else {
                        PresenceRecord::Stale { updated_at }
                    };
                } else if let Ok(delivered) = EventId::try_from(last_id) {
                    observation.delivered = delivered;
                }
            }
            Ok(observation)
        })
    }
}

/// Whether a presence heartbeat stamped `updated_at` is younger than
/// [`MONITOR_PRESENCE_TTL`] at `now`. A stamp that does not parse cannot prove
/// a live reader; one from the future (clock skew between writers) is fresh.
pub(crate) fn heartbeat_is_fresh(updated_at: &str, now: DateTime<Utc>) -> bool {
    let Ok(updated_at) = DateTime::parse_from_rfc3339(updated_at) else {
        return false;
    };
    let age = now.signed_duration_since(updated_at.with_timezone(&Utc));
    let ttl = chrono::Duration::from_std(MONITOR_PRESENCE_TTL).unwrap_or(chrono::Duration::MAX);
    age <= ttl
}
