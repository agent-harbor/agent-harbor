// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor event-spool + append-ack contract + data-class drop policy —
//! Durable-Execution-State-and-HA M8 (chunk M8c, §4).
//!
//! This module implements the spec's "'Events buffered' must be bounded AND
//! reuse the existing protocol" decision. Rather than invent a new
//! event-recovery mechanism, it reuses the hot-upgrade session-runner protocol
//! ([`Daemon-Hot-Upgrades.md`]): stable session runners, **sequenced frames**,
//! and **explicit durable acknowledgements**, and it builds on the M5
//! [`crate::session_events::SessionEventStore`] cursor that the SSE reconnect
//! path already resumes from.
//!
//! ## Frame identity
//!
//! Every event frame carries the canonical identity tuple
//! [`FrameId`] = `(session_id, stream_id, producer_epoch, sequence_number)`:
//!
//! - `producer_epoch` bumps when a session runner is recreated, so a frame from
//!   a new runner generation can never collide with the old generation's
//!   sequence space;
//! - `sequence_number` is strictly increasing within
//!   `(session_id, stream_id, producer_epoch)`.
//!
//! The durable [`EventAppendStore`] is UNIQUE on the full tuple (`event_append_log`
//! PRIMARY KEY), so a replayed frame is deduped at the storage layer — never a
//! second row.
//!
//! ## Append-ack contract
//!
//! 1. The executor (session runner) spools frames locally on its own disk in the
//!    bounded, envelope-encrypted, checksummed [`ExecutorSpool`]. This is the
//!    **authoritative copy until durably acked** — not gateway memory, not
//!    implicitly object storage.
//! 2. The executor streams frames to the gateway. The gateway appends them to the
//!    durable [`EventAppendStore`] and returns a **cumulative ack through
//!    sequence N** — but ONLY after the append store row is durable. Gateway
//!    memory is never the sole durable copy of an acked event.
//! 3. The executor deletes local segments only **past** the cumulative ack, and
//!    on reconnect **resumes from the last acked tuple** (`acked_sequence + 1`).
//!    Duplicate retransmission across the gap is expected and deduped on the
//!    tuple.
//!
//! ## Bounds, marks, and the data-class drop policy
//!
//! The spool is bounded by max-bytes + max-age **per session and per tenant**.
//! As it fills it crosses [`SpoolMarks`] high → critical → hard marks. On the
//! hard mark, [`DataClass`] decides the action:
//!
//! - [`DataClass::Audit`] / [`DataClass::Lifecycle`] / [`DataClass::CommandOutcome`]
//!   are NEVER dropped (admitted even past the hard mark);
//! - [`DataClass::RequiredRecording`] (mandatory AHR/PTY) **pauses or safely
//!   stops the session** rather than dropping required data;
//! - [`DataClass::BestEffortMetric`] is aggregated-or-dropped with a counter;
//! - [`DataClass::ReconstructableUi`] is dropped and rebuilt later from durable
//!   sources.
//!
//! [`Daemon-Hot-Upgrades.md`]: ../../../specs/Public/Daemon-Hot-Upgrades.md

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::aead::{DEFAULT_ALG, open, seal};
pub use ah_vault_crypto::key::KEY_LEN;
use sqlx::{AnyPool, Row};

use crate::db_time::db_now;
use crate::dialect::portable;

/// `fsync` a directory entry's parent so a freshly-created / renamed entry is
/// durable. Windows: `File::open` on a directory returns `PermissionDenied`
/// (opening a directory handle needs `FILE_FLAG_BACKUP_SEMANTICS`, which
/// `std::fs::OpenOptions` doesn't expose), and NTFS journals directory
/// entries on file close rather than a separate directory fsync — so the
/// no-op is not a durability weakening on Windows.
fn fsync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let f = std::fs::File::open(dir)?;
        f.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

// ===========================================================================
// Frame identity
// ===========================================================================

/// The canonical event-frame identity tuple
/// `(session_id, stream_id, producer_epoch, sequence_number)` (§4).
///
/// Unique in the [`EventAppendStore`]; the dedup + resume contract is defined on
/// it. `producer_epoch` bumps when a session runner is recreated;
/// `sequence_number` is strictly increasing within `(session, stream, epoch)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FrameId {
    pub session_id: String,
    pub stream_id: String,
    pub producer_epoch: i64,
    pub sequence_number: i64,
}

impl FrameId {
    pub fn new(
        session_id: impl Into<String>,
        stream_id: impl Into<String>,
        producer_epoch: i64,
        sequence_number: i64,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            stream_id: stream_id.into(),
            producer_epoch,
            sequence_number,
        }
    }
}

/// A complete event frame: identity + data class + kind + payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventFrame {
    pub id: FrameId,
    pub data_class: DataClass,
    pub kind: String,
    pub payload: Option<String>,
}

impl EventFrame {
    /// Byte length used for byte-bounds accounting: payload + kind + tuple
    /// overhead. A non-zero floor keeps an empty-payload frame from counting as
    /// free toward the bound.
    pub fn byte_len(&self) -> i64 {
        let payload = self.payload.as_ref().map(|p| p.len()).unwrap_or(0);
        (payload + self.kind.len() + self.id.stream_id.len() + 32) as i64
    }
}

// ===========================================================================
// Data classes + drop policy
// ===========================================================================

/// The data class of an event frame — drives the hard-mark drop policy (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DataClass {
    /// Audit events — NEVER dropped.
    Audit,
    /// Command-outcome events — NEVER dropped.
    CommandOutcome,
    /// Session lifecycle events — NEVER dropped.
    Lifecycle,
    /// Required AHR/PTY recording — at the hard mark the session PAUSES or
    /// safely stops rather than dropping required data.
    RequiredRecording,
    /// Best-effort metrics — aggregate-or-drop with a counter.
    BestEffortMetric,
    /// Reconstructable UI projections — dropped and rebuilt from durable
    /// sources.
    ReconstructableUi,
}

impl DataClass {
    /// The stored discriminator string (round-trips through the append store).
    pub fn as_str(&self) -> &'static str {
        match self {
            DataClass::Audit => "audit",
            DataClass::CommandOutcome => "command_outcome",
            DataClass::Lifecycle => "lifecycle",
            DataClass::RequiredRecording => "required_recording",
            DataClass::BestEffortMetric => "best_effort_metric",
            DataClass::ReconstructableUi => "reconstructable_ui",
        }
    }

    /// Parse a stored discriminator string back into a [`DataClass`].
    pub fn from_str_opt(s: &str) -> Option<DataClass> {
        Some(match s {
            "audit" => DataClass::Audit,
            "command_outcome" => DataClass::CommandOutcome,
            "lifecycle" => DataClass::Lifecycle,
            "required_recording" => DataClass::RequiredRecording,
            "best_effort_metric" => DataClass::BestEffortMetric,
            "reconstructable_ui" => DataClass::ReconstructableUi,
            _ => return None,
        })
    }

    /// True for classes that are NEVER dropped — admitted even past the hard
    /// mark.
    pub fn is_never_dropped(&self) -> bool {
        matches!(
            self,
            DataClass::Audit | DataClass::CommandOutcome | DataClass::Lifecycle
        )
    }
}

/// The admission decision the [`ExecutorSpool`] returns for a frame offered at
/// or past the hard mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmitOutcome {
    /// The frame was spooled (room available, or a never-dropped class admitted
    /// past the hard mark).
    Spooled,
    /// The hard mark is reached and the frame is required recording: the caller
    /// MUST pause (or safely stop) the session rather than dropping. The runner
    /// re-offers the frame after the spool drains.
    PauseSession,
    /// The frame was dropped by class (best-effort metric / reconstructable UI),
    /// counted in [`SpoolCounters`].
    Dropped(DataClass),
}

// ===========================================================================
// Bounds + marks
// ===========================================================================

/// Per-session and per-tenant byte + age bounds, and the high/critical/hard
/// marks expressed as fractions of the byte bound (§4). The concrete hosted
/// limits are a platform profile; this is the open-crate mechanism with safe
/// defaults derived from the hosted profile.
#[derive(Debug, Clone, Copy)]
pub struct SpoolMarks {
    /// Per-session max spooled bytes.
    pub max_session_bytes: i64,
    /// Per-tenant max spooled bytes (across all of the tenant's sessions on
    /// this executor).
    pub max_tenant_bytes: i64,
    /// Max age (seconds) a spooled-but-unacked frame may sit before it forces
    /// pressure handling.
    pub max_age_secs: i64,
    /// High mark — a soft signal to start applying gateway→executor
    /// backpressure (fraction of `max_session_bytes`).
    pub high_frac: f64,
    /// Critical mark — backpressure is mandatory above this.
    pub critical_frac: f64,
    /// Hard mark — the drop policy engages above this.
    pub hard_frac: f64,
}

impl Default for SpoolMarks {
    fn default() -> Self {
        // Defaults mirror the hosted-profile spool limits: a per-session cap
        // well under the per-tenant cap, marks at 70/85/95%.
        Self {
            max_session_bytes: 64 * 1024 * 1024,
            max_tenant_bytes: 512 * 1024 * 1024,
            max_age_secs: 24 * 60 * 60,
            high_frac: 0.70,
            critical_frac: 0.85,
            hard_frac: 0.95,
        }
    }
}

impl SpoolMarks {
    pub fn high_bytes(&self) -> i64 {
        (self.max_session_bytes as f64 * self.high_frac) as i64
    }
    pub fn critical_bytes(&self) -> i64 {
        (self.max_session_bytes as f64 * self.critical_frac) as i64
    }
    pub fn hard_bytes(&self) -> i64 {
        (self.max_session_bytes as f64 * self.hard_frac) as i64
    }

    /// True once `session_bytes + incoming` reaches the per-session hard mark OR
    /// `tenant_bytes + incoming` reaches the per-tenant cap (§4 hard mark, checked
    /// against BOTH the per-session and per-tenant fills). Shared by the
    /// executor-local [`ExecutorSpool`] and the gateway-side ingest gate so both
    /// engage the drop policy at exactly the same threshold (DRY).
    pub fn at_hard_mark(&self, session_bytes: i64, incoming: i64) -> bool {
        self.at_hard_mark_with_tenant(session_bytes, 0, incoming)
    }

    /// Hard-mark check against both the per-session and per-tenant fills.
    pub fn at_hard_mark_with_tenant(
        &self,
        session_bytes: i64,
        tenant_bytes: i64,
        incoming: i64,
    ) -> bool {
        let s = session_bytes + incoming;
        let t = tenant_bytes + incoming;
        s >= self.hard_bytes() || t >= self.max_tenant_bytes
    }

    /// The [`Backpressure`] level for the given per-session + per-tenant fills
    /// (max of the two pressures). Shared by the executor spool and the gateway
    /// gate so the gateway→executor backpressure signal uses identical marks.
    pub fn backpressure_for(&self, session_bytes: i64, tenant_bytes: i64) -> Backpressure {
        let s = session_bytes;
        let t = tenant_bytes;
        let session_hard = s >= self.hard_bytes();
        let tenant_hard = t >= self.max_tenant_bytes;
        if session_hard || tenant_hard {
            Backpressure::Hard
        } else if s >= self.critical_bytes()
            || t >= (self.max_tenant_bytes as f64 * self.critical_frac) as i64
        {
            Backpressure::Critical
        } else if s >= self.high_bytes()
            || t >= (self.max_tenant_bytes as f64 * self.high_frac) as i64
        {
            Backpressure::High
        } else {
            Backpressure::None
        }
    }
}

/// The backpressure level the executor signals to the gateway (and that the
/// gateway propagates back to the executor's producers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backpressure {
    /// Below the high mark — full speed.
    None,
    /// Between high and critical — slow producers.
    High,
    /// Between critical and hard — apply hard backpressure.
    Critical,
    /// At/over the hard mark — only never-dropped classes still admitted.
    Hard,
}

/// Drop / pressure counters surfaced for metrics (the §4 "with counters"
/// requirement). All atomic so a producer thread and an observer can read
/// concurrently.
#[derive(Debug, Default)]
pub struct SpoolCounters {
    pub spooled: AtomicU64,
    pub acked: AtomicU64,
    pub deleted_past_ack: AtomicU64,
    pub dropped_best_effort: AtomicU64,
    pub dropped_reconstructable_ui: AtomicU64,
    pub session_paused: AtomicU64,
    pub deduped_replays: AtomicU64,
}

impl SpoolCounters {
    pub fn dropped_total(&self) -> u64 {
        self.dropped_best_effort.load(Ordering::Relaxed)
            + self.dropped_reconstructable_ui.load(Ordering::Relaxed)
    }
}

// ===========================================================================
// Errors
// ===========================================================================

/// Errors specific to the event-spool / append-store layer.
#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("crypto error: {0}")]
    Crypto(String),
    #[error("corrupt spool segment: {0}")]
    Corrupt(String),
}

/// Result alias.
pub type SpoolResult<T> = std::result::Result<T, SpoolError>;

// ===========================================================================
// Durable append store (the gateway's durability point)
// ===========================================================================

/// The result of appending a frame to the durable [`EventAppendStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// The frame was durably persisted for the first time.
    Appended,
    /// The frame's full tuple already existed — a deduped replay, no new row.
    Deduped,
}

/// The durable, deduped event append store over `event_append_log` +
/// `event_append_acks` (§4). The GATEWAY appends frames here and advances the
/// cumulative ack ONLY after the append is durable. Both dialects (SQLite local
/// + PostgreSQL HA) via [`portable`].
pub struct EventAppendStore<'a> {
    /// Writer/primary pool. ALL durability + ack + dedup reads use this — they
    /// are read-after-write for the replay contract and must never observe a
    /// lagging replica.
    pool: &'a AnyPool,
    /// Optional replica reader pool for the explicitly stale-tolerant history
    /// projection rebuild ([`read_history_after`](Self::read_history_after)).
    /// `None` falls back to the primary. Set via [`with_reader`](Self::with_reader).
    reader: Option<&'a AnyPool>,
}

impl<'a> EventAppendStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool, reader: None }
    }

    /// Attach a replica reader pool used ONLY by the stale-tolerant history
    /// projection read [`read_history_after`](Self::read_history_after). The
    /// durability/ack/dedup path keeps using the primary. Pass the pool that
    /// [`crate::Database::reader_pool`] returns for
    /// [`crate::connection::ReadConsistency::StaleTolerant`].
    pub fn with_reader(mut self, reader: &'a AnyPool) -> Self {
        self.reader = Some(reader);
        self
    }

    /// Append one frame durably. Returns [`AppendOutcome::Deduped`] without a
    /// new row when the full identity tuple already exists (the deduped-replay
    /// path). The uniqueness is enforced by the `event_append_log` PRIMARY KEY,
    /// so concurrent / replayed appends never produce a duplicate row.
    pub async fn append(&self, frame: &EventFrame) -> SpoolResult<AppendOutcome> {
        // Pre-check the tuple so a replay is reported as a deduped no-op rather
        // than surfacing a PK-violation error (and so the count of rows stays
        // exactly one per tuple). The INSERT is still the authority: if a race
        // slips a row in between the check and the INSERT, the PK rejects the
        // loser and we report Deduped.
        let exists_sql = portable(
            self.pool,
            r#"SELECT 1 AS present FROM event_append_log
                WHERE session_id = ? AND stream_id = ?
                  AND producer_epoch = ? AND sequence_number = ?"#,
        )
        .await?;
        let already = sqlx::query(&exists_sql)
            .bind(&frame.id.session_id)
            .bind(&frame.id.stream_id)
            .bind(frame.id.producer_epoch)
            .bind(frame.id.sequence_number)
            .fetch_optional(self.pool)
            .await?;
        if already.is_some() {
            return Ok(AppendOutcome::Deduped);
        }

        let now = db_now(self.pool).await?;
        let insert_sql = portable(
            self.pool,
            r#"INSERT INTO event_append_log
                (session_id, stream_id, producer_epoch, sequence_number,
                 data_class, kind, payload, byte_len, created_at)
               VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"#,
        )
        .await?;
        let res = sqlx::query(&insert_sql)
            .bind(&frame.id.session_id)
            .bind(&frame.id.stream_id)
            .bind(frame.id.producer_epoch)
            .bind(frame.id.sequence_number)
            .bind(frame.data_class.as_str())
            .bind(&frame.kind)
            .bind(frame.payload.as_deref())
            .bind(frame.byte_len())
            .bind(&now)
            .execute(self.pool)
            .await;
        match res {
            Ok(_) => Ok(AppendOutcome::Appended),
            // A racing append of the same tuple lost the PK — that is a deduped
            // replay, not an error.
            Err(_) => Ok(AppendOutcome::Deduped),
        }
    }

    /// Advance the durable cumulative ack for `(session, stream, epoch)` to
    /// `acked_sequence`. Monotonic: never lowers an existing watermark. Called
    /// by the gateway ONLY after [`append`](Self::append) made the frame
    /// durable.
    pub async fn advance_ack(
        &self,
        session_id: &str,
        stream_id: &str,
        producer_epoch: i64,
        acked_sequence: i64,
    ) -> SpoolResult<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"INSERT INTO event_append_acks
                (session_id, stream_id, producer_epoch, acked_sequence, updated_at)
               VALUES (?, ?, ?, ?, ?)
               ON CONFLICT(session_id, stream_id, producer_epoch) DO UPDATE SET
                 acked_sequence = CASE
                   WHEN excluded.acked_sequence > event_append_acks.acked_sequence
                   THEN excluded.acked_sequence
                   ELSE event_append_acks.acked_sequence END,
                 updated_at = excluded.updated_at"#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(session_id)
            .bind(stream_id)
            .bind(producer_epoch)
            .bind(acked_sequence)
            .bind(&now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Read the durable cumulative ack watermark for `(session, stream, epoch)`
    /// (0 when never acked). The executor reads this on reconnect to resume from
    /// `acked_sequence + 1` and to delete spool segments past the ack.
    pub async fn acked_sequence(
        &self,
        session_id: &str,
        stream_id: &str,
        producer_epoch: i64,
    ) -> SpoolResult<i64> {
        let sql = portable(
            self.pool,
            r#"SELECT acked_sequence FROM event_append_acks
                WHERE session_id = ? AND stream_id = ? AND producer_epoch = ?"#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(stream_id)
            .bind(producer_epoch)
            .fetch_optional(self.pool)
            .await?;
        Ok(row.map(|r| r.try_get::<i64, _>("acked_sequence")).transpose()?.unwrap_or(0))
    }

    /// Count durable rows for `(session, stream)` — used by tests + the
    /// reconciler to assert dedup left exactly one row per tuple.
    pub async fn row_count(&self, session_id: &str, stream_id: &str) -> SpoolResult<i64> {
        let sql = portable(
            self.pool,
            r#"SELECT COUNT(*) AS n FROM event_append_log
                WHERE session_id = ? AND stream_id = ?"#,
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).bind(stream_id).fetch_one(self.pool).await?;
        Ok(row.try_get::<i64, _>("n")?)
    }

    /// The highest `producer_epoch` durably recorded for `(session, stream)`
    /// across both the append log and the ack table (0 when none). A new runner
    /// generation opens at `max_producer_epoch + 1` so its sequence space never
    /// collides with a prior generation's.
    pub async fn max_producer_epoch(&self, session_id: &str, stream_id: &str) -> SpoolResult<i64> {
        let sql = portable(
            self.pool,
            r#"SELECT COALESCE(MAX(e), 0) AS max_epoch FROM (
                   SELECT producer_epoch AS e FROM event_append_log
                     WHERE session_id = ? AND stream_id = ?
                   UNION ALL
                   SELECT producer_epoch AS e FROM event_append_acks
                     WHERE session_id = ? AND stream_id = ?
               ) AS u"#,
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(stream_id)
            .bind(session_id)
            .bind(stream_id)
            .fetch_one(self.pool)
            .await?;
        Ok(row.try_get::<i64, _>("max_epoch")?)
    }

    /// Read durable frames after a cursor sequence, in order — the gap-free,
    /// duplicate-free resume the SSE/projection rebuild path uses.
    pub async fn read_after(
        &self,
        session_id: &str,
        stream_id: &str,
        producer_epoch: i64,
        after_sequence: i64,
    ) -> SpoolResult<Vec<EventFrame>> {
        let sql = portable(
            self.pool,
            r#"SELECT session_id, stream_id, producer_epoch, sequence_number,
                      data_class, kind, payload
                 FROM event_append_log
                WHERE session_id = ? AND stream_id = ?
                  AND producer_epoch = ? AND sequence_number > ?
                ORDER BY sequence_number ASC"#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(session_id)
            .bind(stream_id)
            .bind(producer_epoch)
            .bind(after_sequence)
            .fetch_all(self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                let dc: String = row.try_get("data_class")?;
                Ok(EventFrame {
                    id: FrameId {
                        session_id: row.try_get("session_id")?,
                        stream_id: row.try_get("stream_id")?,
                        producer_epoch: row.try_get("producer_epoch")?,
                        sequence_number: row.try_get("sequence_number")?,
                    },
                    data_class: DataClass::from_str_opt(&dc)
                        .ok_or_else(|| SpoolError::Corrupt(format!("data_class {dc}")))?,
                    kind: row.try_get("kind")?,
                    payload: row.try_get("payload")?,
                })
            })
            .collect()
    }

    /// Read durable frames after a cursor sequence for the **stale-tolerant
    /// history / projection-rebuild** view (§4 read-routing policy: replicas
    /// are allowed only for explicitly stale-tolerant history/analytics).
    ///
    /// Unlike [`read_after`](Self::read_after) — which serves the gap-free
    /// resume on the primary so the replay contract is exact — this read serves
    /// after-the-fact history browsing where a few seconds of replica lag is
    /// acceptable. It routes to the configured replica reader pool when one was
    /// attached with [`with_reader`](Self::with_reader), and falls back to the
    /// primary otherwise. The high-volume `event_append_log` is the
    /// time-partition target for this read path (see the migration notes).
    pub async fn read_history_after(
        &self,
        session_id: &str,
        stream_id: &str,
        producer_epoch: i64,
        after_sequence: i64,
    ) -> SpoolResult<Vec<EventFrame>> {
        let read_pool = self.reader.unwrap_or(self.pool);
        let sql = portable(
            read_pool,
            r#"SELECT session_id, stream_id, producer_epoch, sequence_number,
                      data_class, kind, payload
                 FROM event_append_log
                WHERE session_id = ? AND stream_id = ?
                  AND producer_epoch = ? AND sequence_number > ?
                ORDER BY sequence_number ASC"#,
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(session_id)
            .bind(stream_id)
            .bind(producer_epoch)
            .bind(after_sequence)
            .fetch_all(read_pool)
            .await?;
        rows.iter()
            .map(|row| {
                let dc: String = row.try_get("data_class")?;
                Ok(EventFrame {
                    id: FrameId {
                        session_id: row.try_get("session_id")?,
                        stream_id: row.try_get("stream_id")?,
                        producer_epoch: row.try_get("producer_epoch")?,
                        sequence_number: row.try_get("sequence_number")?,
                    },
                    data_class: DataClass::from_str_opt(&dc)
                        .ok_or_else(|| SpoolError::Corrupt(format!("data_class {dc}")))?,
                    kind: row.try_get("kind")?,
                    payload: row.try_get("payload")?,
                })
            })
            .collect()
    }
}

// Read-routing policy (§4): the append store's CRITICAL reads (ack watermark,
// dedup pre-check, resume `read_after`) are read-after-write for the replay
// contract → Strong/primary. Its one stale-tolerant read,
// `read_history_after`, opts into the replica explicitly via `with_reader`, so
// the store as a whole declares Strong (the safe default for `store_pool`).
impl crate::connection::RoutedReads for EventAppendStore<'_> {
    const READ_CONSISTENCY: crate::connection::ReadConsistency =
        crate::connection::ReadConsistency::Strong;
}

// ===========================================================================
// Executor-local spool (authoritative until acked)
// ===========================================================================

/// One on-disk spool segment file: a batch of frames, envelope-encrypted +
/// checksummed (the AEAD tag is the integrity check). A segment is deletable
/// once its highest sequence is <= the durable cumulative ack.
const SEGMENT_PREFIX: &str = "seg-";

/// The executor (session-runner) local spool: the AUTHORITATIVE copy of frames
/// until they are durably acked (§4). Frames are batched into encrypted segment
/// files on the runner's own disk. The spool tracks per-session + per-tenant
/// byte/age bounds, enforces the data-class drop policy at the hard mark,
/// signals backpressure, and on reconnect resumes from the durable ack.
pub struct ExecutorSpool {
    session_id: String,
    stream_id: String,
    tenant_id: String,
    producer_epoch: i64,
    dir: PathBuf,
    key: SymmetricKey,
    marks: SpoolMarks,
    counters: Arc<SpoolCounters>,
    /// In-order, unacked frames still held locally (authoritative copy).
    pending: BTreeMap<i64, EventFrame>,
    /// Bytes currently held in `pending` (this session).
    session_bytes: i64,
    /// Shared, per-tenant byte counter across this tenant's sessions on the
    /// executor. The hard/critical marks are checked against BOTH this and the
    /// per-session counter.
    tenant_bytes: Arc<AtomicU64>,
    /// The last sequence the executor has been told is durably acked.
    last_acked: i64,
    /// The next sequence the local producer will assign.
    next_seq: i64,
}

impl ExecutorSpool {
    /// Open (or recover) a spool for one `(session, stream)` producer
    /// generation. `dir` is the runner's spool directory; existing segments are
    /// recovered into `pending` (decrypted + checksummed) so a restart keeps the
    /// authoritative copy.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        dir: impl Into<PathBuf>,
        session_id: impl Into<String>,
        stream_id: impl Into<String>,
        tenant_id: impl Into<String>,
        producer_epoch: i64,
        key: SymmetricKey,
        marks: SpoolMarks,
        counters: Arc<SpoolCounters>,
        tenant_bytes: Arc<AtomicU64>,
    ) -> SpoolResult<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        let mut spool = Self {
            session_id: session_id.into(),
            stream_id: stream_id.into(),
            tenant_id: tenant_id.into(),
            producer_epoch,
            dir,
            key,
            marks,
            counters,
            pending: BTreeMap::new(),
            session_bytes: 0,
            tenant_bytes,
            last_acked: 0,
            next_seq: 1,
        };
        spool.recover()?;
        Ok(spool)
    }

    fn segment_path(&self, seq: i64) -> PathBuf {
        self.dir.join(format!("{SEGMENT_PREFIX}{:020}.aead", seq))
    }

    /// Recover persisted segments from disk into `pending` (a restart keeps the
    /// authoritative copy). Decrypts + verifies each segment.
    fn recover(&mut self) -> SpoolResult<()> {
        let mut entries: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with(SEGMENT_PREFIX) && n.ends_with(".aead"))
                .unwrap_or(false)
            {
                entries.push(path);
            }
        }
        entries.sort();
        for path in entries {
            let blob = std::fs::read(&path)?;
            let frame = self.decode_segment(&blob)?;
            // Only restore frames that belong to this producer generation.
            if frame.id.producer_epoch == self.producer_epoch
                && frame.id.session_id == self.session_id
                && frame.id.stream_id == self.stream_id
            {
                let bytes = frame.byte_len();
                if self.pending.insert(frame.id.sequence_number, frame).is_none() {
                    self.session_bytes += bytes;
                    self.tenant_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
                }
            }
        }
        if let Some((&max_seq, _)) = self.pending.iter().next_back() {
            self.next_seq = max_seq + 1;
        }
        Ok(())
    }

    /// The AAD binds the ciphertext to the frame identity so a segment cannot be
    /// silently swapped between sessions/streams/epochs.
    fn aad(&self, frame: &EventFrame) -> Vec<u8> {
        format!(
            "{}|{}|{}|{}",
            frame.id.session_id,
            frame.id.stream_id,
            frame.id.producer_epoch,
            frame.id.sequence_number
        )
        .into_bytes()
    }

    fn decode_segment(&self, blob: &[u8]) -> SpoolResult<EventFrame> {
        // On-disk format: a 4-byte big-endian header length, the cleartext
        // identity header (used as the AEAD AAD — tampering with it fails the
        // open), then the key-committing AEAD ciphertext whose Poly1305 tag is
        // the integrity checksum.
        if blob.len() < 4 {
            return Err(SpoolError::Corrupt("segment too short".into()));
        }
        let header_len = u32::from_be_bytes([blob[0], blob[1], blob[2], blob[3]]) as usize;
        if blob.len() < 4 + header_len {
            return Err(SpoolError::Corrupt("segment header truncated".into()));
        }
        let aad = &blob[4..4 + header_len];
        let ciphertext = &blob[4 + header_len..];
        let plaintext =
            open(&self.key, ciphertext, aad).map_err(|e| SpoolError::Crypto(e.to_string()))?;
        let record: serde_json::Value = serde_json::from_slice(&plaintext)?;
        let dc = record["data_class"].as_str().unwrap_or("");
        Ok(EventFrame {
            id: FrameId {
                session_id: record["session_id"].as_str().unwrap_or_default().to_string(),
                stream_id: record["stream_id"].as_str().unwrap_or_default().to_string(),
                producer_epoch: record["producer_epoch"].as_i64().unwrap_or_default(),
                sequence_number: record["sequence_number"].as_i64().unwrap_or_default(),
            },
            data_class: DataClass::from_str_opt(dc)
                .ok_or_else(|| SpoolError::Corrupt(format!("data_class {dc}")))?,
            kind: record["kind"].as_str().unwrap_or_default().to_string(),
            payload: record["payload"].as_str().map(|s| s.to_string()),
        })
    }

    /// Persist one segment file durably (write + fsync + fsync dir). The
    /// cleartext identity header is the AEAD AAD so tampering fails open.
    fn write_segment(&self, frame: &EventFrame) -> SpoolResult<()> {
        use std::io::Write;
        let aad = self.aad(frame);
        let ciphertext = self.encode_segment_ct(frame, &aad)?;
        let mut blob = Vec::with_capacity(4 + aad.len() + ciphertext.len());
        blob.extend_from_slice(&(aad.len() as u32).to_be_bytes());
        blob.extend_from_slice(&aad);
        blob.extend_from_slice(&ciphertext);

        let path = self.segment_path(frame.id.sequence_number);
        let tmp = path.with_extension("aead.tmp");
        {
            let mut f =
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
            f.write_all(&blob)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        if let Some(parent) = path.parent() {
            fsync_dir(parent)?;
        }
        Ok(())
    }

    fn encode_segment_ct(&self, frame: &EventFrame, aad: &[u8]) -> SpoolResult<Vec<u8>> {
        let record = serde_json::json!({
            "session_id": frame.id.session_id,
            "stream_id": frame.id.stream_id,
            "producer_epoch": frame.id.producer_epoch,
            "sequence_number": frame.id.sequence_number,
            "data_class": frame.data_class.as_str(),
            "kind": frame.kind,
            "payload": frame.payload,
        });
        let plaintext = serde_json::to_vec(&record)?;
        seal(DEFAULT_ALG, &self.key, &plaintext, aad).map_err(|e| SpoolError::Crypto(e.to_string()))
    }

    /// Current per-session spooled bytes.
    pub fn session_bytes(&self) -> i64 {
        self.session_bytes
    }

    /// Current per-tenant spooled bytes (shared across the tenant's sessions).
    pub fn tenant_bytes(&self) -> u64 {
        self.tenant_bytes.load(Ordering::Relaxed)
    }

    /// The backpressure level the executor should signal to the gateway given
    /// the current spool fill (max of per-session + per-tenant pressure).
    pub fn backpressure(&self) -> Backpressure {
        self.marks.backpressure_for(self.session_bytes, self.tenant_bytes() as i64)
    }

    /// True once the spool is at/over the hard mark (per session OR per tenant).
    fn at_hard_mark(&self, incoming: i64) -> bool {
        self.marks.at_hard_mark_with_tenant(
            self.session_bytes,
            self.tenant_bytes() as i64,
            incoming,
        )
    }

    /// Allocate the next sequence number for a locally-produced frame.
    pub fn next_sequence(&self) -> i64 {
        self.next_seq
    }

    /// The producer epoch of this spool generation.
    pub fn producer_epoch(&self) -> i64 {
        self.producer_epoch
    }

    /// Offer a producer payload to the spool. Assigns the next sequence number,
    /// applies the data-class drop policy at the hard mark, and on admission
    /// durably writes the segment + holds the frame in the authoritative
    /// `pending` set. Returns the [`AdmitOutcome`].
    pub fn offer(
        &mut self,
        data_class: DataClass,
        kind: impl Into<String>,
        payload: Option<String>,
    ) -> SpoolResult<(AdmitOutcome, FrameId)> {
        let id = FrameId::new(
            self.session_id.clone(),
            self.stream_id.clone(),
            self.producer_epoch,
            self.next_seq,
        );
        let frame = EventFrame {
            id: id.clone(),
            data_class,
            kind: kind.into(),
            payload,
        };
        let incoming = frame.byte_len();

        // Hard-mark drop policy by data class (§4).
        if self.at_hard_mark(incoming) && !data_class.is_never_dropped() {
            match data_class {
                DataClass::RequiredRecording => {
                    // Required AHR/PTY: pause (or safely stop) the session rather
                    // than dropping. Do NOT advance next_seq — the runner
                    // re-offers this frame after the spool drains.
                    self.counters.session_paused.fetch_add(1, Ordering::Relaxed);
                    return Ok((AdmitOutcome::PauseSession, id));
                }
                DataClass::BestEffortMetric => {
                    // Aggregate-or-drop with a counter. The sequence is NOT
                    // consumed: a dropped frame never gets a transmitted identity,
                    // so the gateway's cumulative-ack sequence space stays
                    // gap-free over the frames that ARE delivered.
                    self.counters.dropped_best_effort.fetch_add(1, Ordering::Relaxed);
                    return Ok((AdmitOutcome::Dropped(DataClass::BestEffortMetric), id));
                }
                DataClass::ReconstructableUi => {
                    // Dropped + rebuilt from durable sources later. As above, the
                    // sequence is not consumed.
                    self.counters.dropped_reconstructable_ui.fetch_add(1, Ordering::Relaxed);
                    return Ok((AdmitOutcome::Dropped(DataClass::ReconstructableUi), id));
                }
                _ => unreachable!("never-dropped classes handled above"),
            }
        }

        // Admit: durably write the segment, hold authoritative copy.
        self.write_segment(&frame)?;
        self.session_bytes += incoming;
        self.tenant_bytes.fetch_add(incoming as u64, Ordering::Relaxed);
        self.pending.insert(self.next_seq, frame);
        self.counters.spooled.fetch_add(1, Ordering::Relaxed);
        self.next_seq += 1;
        Ok((AdmitOutcome::Spooled, id))
    }

    /// The unacked frames the executor must (re)transmit to the gateway, in
    /// order, starting AFTER the last acked sequence. On reconnect this is the
    /// resume-from-last-ack set; duplicates of already-appended frames are
    /// expected and deduped by the append store on the tuple.
    pub fn unacked(&self) -> Vec<EventFrame> {
        self.pending.range((self.last_acked + 1)..).map(|(_, f)| f.clone()).collect()
    }

    /// Apply a cumulative ack through `acked_sequence` (received from the gateway
    /// AFTER the append store made the frames durable). Deletes local segments
    /// past the ack and frees their bytes. Monotonic. Returns the number of
    /// segments deleted.
    pub fn apply_ack(&mut self, acked_sequence: i64) -> SpoolResult<usize> {
        if acked_sequence <= self.last_acked {
            return Ok(0);
        }
        let to_delete: Vec<i64> =
            self.pending.range(..=acked_sequence).map(|(&seq, _)| seq).collect();
        let mut deleted = 0;
        for seq in to_delete {
            if let Some(frame) = self.pending.remove(&seq) {
                let bytes = frame.byte_len();
                self.session_bytes -= bytes;
                self.tenant_bytes.fetch_sub(bytes as u64, Ordering::Relaxed);
                let path = self.segment_path(seq);
                if path.exists() {
                    std::fs::remove_file(&path)?;
                }
                deleted += 1;
            }
        }
        self.last_acked = acked_sequence;
        self.counters.acked.fetch_add(1, Ordering::Relaxed);
        self.counters.deleted_past_ack.fetch_add(deleted as u64, Ordering::Relaxed);
        Ok(deleted)
    }

    /// The executor's view of the last cumulative ack it has applied.
    pub fn last_acked(&self) -> i64 {
        self.last_acked
    }

    /// Count of frames still held locally (authoritative, unacked).
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Re-sync the local ack watermark from the durable append store (used on
    /// reconnect): set `last_acked` to the durable value and drop any locally
    /// held segments already covered by it. This is how the executor "resumes
    /// from the last acked tuple" after a gateway/executor restart.
    pub fn resync_from_durable_ack(&mut self, durable_acked: i64) -> SpoolResult<usize> {
        self.apply_ack(durable_acked)
    }

    pub fn tenant_id(&self) -> &str {
        &self.tenant_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::Database;
    use ah_vault_crypto::key::KEY_LEN;
    use std::path::Path;

    fn test_key() -> SymmetricKey {
        SymmetricKey::from_bytes([0x42; KEY_LEN])
    }

    fn open_spool(
        dir: &Path,
        epoch: i64,
        marks: SpoolMarks,
    ) -> (ExecutorSpool, Arc<SpoolCounters>) {
        let counters = Arc::new(SpoolCounters::default());
        let tenant_bytes = Arc::new(AtomicU64::new(0));
        let spool = ExecutorSpool::open(
            dir,
            "s1",
            "events",
            "tenant-a",
            epoch,
            test_key(),
            marks,
            counters.clone(),
            tenant_bytes,
        )
        .unwrap();
        (spool, counters)
    }

    #[tokio::test]
    async fn append_store_dedups_on_full_tuple() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EventAppendStore::new(db.pool());
        let frame = EventFrame {
            id: FrameId::new("s1", "events", 1, 1),
            data_class: DataClass::Lifecycle,
            kind: "started".into(),
            payload: None,
        };
        assert_eq!(store.append(&frame).await.unwrap(), AppendOutcome::Appended);
        // Replay the same tuple — deduped, no second row.
        assert_eq!(store.append(&frame).await.unwrap(), AppendOutcome::Deduped);
        assert_eq!(store.row_count("s1", "events").await.unwrap(), 1);
    }

    #[tokio::test]
    async fn spool_offer_persists_and_ack_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut spool, counters) = open_spool(dir.path(), 1, SpoolMarks::default());
        let (out, id) = spool.offer(DataClass::Lifecycle, "started", None).unwrap();
        assert_eq!(out, AdmitOutcome::Spooled);
        assert_eq!(id.sequence_number, 1);
        assert_eq!(spool.pending_len(), 1);
        // Segment is on disk.
        assert!(spool.segment_path(1).exists());
        // Ack through 1 deletes it.
        assert_eq!(spool.apply_ack(1).unwrap(), 1);
        assert_eq!(spool.pending_len(), 0);
        assert!(!spool.segment_path(1).exists());
        assert_eq!(counters.deleted_past_ack.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn required_recording_pauses_at_hard_mark() {
        let dir = tempfile::tempdir().unwrap();
        // Tiny bounds so we hit the hard mark immediately.
        let marks = SpoolMarks {
            max_session_bytes: 64,
            max_tenant_bytes: 64,
            hard_frac: 0.5,
            ..SpoolMarks::default()
        };
        let (mut spool, counters) = open_spool(dir.path(), 1, marks);
        // Fill past the hard mark with a never-dropped lifecycle frame (admitted).
        let big = "x".repeat(200);
        let _ = spool.offer(DataClass::Lifecycle, "k", Some(big.clone())).unwrap();
        // Required recording now must pause, not drop.
        let (out, _) = spool.offer(DataClass::RequiredRecording, "ahr", Some(big)).unwrap();
        assert_eq!(out, AdmitOutcome::PauseSession);
        assert_eq!(counters.session_paused.load(Ordering::Relaxed), 1);
    }
}
