// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The persisted per-session wait state (`session_wait_state`; migration
//! `20261120000200_session_wait_state`, specs/Session-Activity-States.md,
//! milestone M1 of the persisted wait state).
//!
//! One row per session: the wait state the REST server projected from the
//! session's events when it last wrote the row, the fold it projected it
//! from, and the high-water mark of each event stream it applied. The REST
//! server owns what the columns mean (`ah_rest_server::wait_state`); this
//! store only keeps the rows. It writes the row inside the transaction of the
//! session event that changed it through a [`crate::SessionEventHook`], so
//! the event and the row commit together or not at all.
//!
//! Reads ([`SessionWaitStateStore::get`], [`SessionWaitStateStore::get_many`],
//! [`SessionWaitStateStore::waiting`]) copy rows; nothing here folds.

use sqlx::{AnyConnection, AnyPool, Row};

use crate::db_time::conn_is_postgres;
use crate::dialect::{portable, portable_conn};

/// How a row came to be, which says whether it is complete
/// (design note §7, "Backfill").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WaitStateOrigin {
    /// Created with its session, so every event of the session was applied
    /// to it: complete.
    Live,
    /// Built by replaying the session's history: complete as of the replay.
    Backfill,
    /// Created by a live event of a session that had no row: the events
    /// before it were never applied, so the backfill must rebuild it.
    Partial,
}

impl WaitStateOrigin {
    /// The spelling stored in the `origin` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Backfill => "backfill",
            Self::Partial => "partial",
        }
    }

    /// The origin `text` spells; `None` for an unknown spelling.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "live" => Some(Self::Live),
            "backfill" => Some(Self::Backfill),
            "partial" => Some(Self::Partial),
            _ => None,
        }
    }
}

/// How far the rows cover the sessions ([`SessionWaitStateStore::progress`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WaitStateProgress {
    /// Every session the server knows: a `sessions` row or a recording
    /// summary.
    pub total: u64,
    /// Those with a complete row of the current fold version.
    pub done: u64,
    /// Those with no row or a `partial` one.
    pub unknown: u64,
}

/// A row whose status is not the `sessions` row's
/// ([`SessionWaitStateStore::status_drift`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusDrift {
    pub session_id: String,
    /// The status the row was projected with.
    pub row_status: Option<String>,
    /// The `sessions` row's status now.
    pub session_status: String,
}

/// One `session_wait_state` row. The column meanings are the migration's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWaitStateRecord {
    pub session_id: String,
    pub org_id: Option<String>,
    pub team_id: Option<String>,
    /// The projected `SessionActivity.state`; `None` when the fold knows
    /// nothing.
    pub state: Option<String>,
    pub state_source: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub state_since: Option<i64>,
    /// The projected `awaiting_input`.
    pub needs_input: bool,
    /// The wait's inbox item kind, in snake case, when [`Self::needs_input`].
    pub kind: Option<String>,
    /// The wait's start (RFC 3339, milliseconds): the inbox item id's time.
    pub entered_at: Option<String>,
    pub question: Option<String>,
    pub request_id: Option<String>,
    /// The wait's source, shown as `awaiting_input_source`: the request of
    /// its latest park that names one. `None` for a row written before the
    /// column existed, whose readers fall back to [`Self::request_id`].
    pub wait_source: Option<String>,
    /// JSON `BudgetPauseState` of a budget pause.
    pub budget: Option<String>,
    /// JSON of the last published state's counts.
    pub counts: Option<String>,
    /// JSON of the last published state's unobservable sources.
    pub unobservable: Option<String>,
    /// JSON of the sources that agreed (milestone M3); `None` before it.
    pub sources: Option<String>,
    /// The session status the row was projected with, as the REST contract
    /// spells it.
    pub status: Option<String>,
    /// JSON of the fold the next event is applied to.
    pub fold: String,
    /// The version of the fold's rules that wrote [`Self::fold`].
    pub fold_version: i64,
    pub origin: WaitStateOrigin,
    /// The highest `session_events.seq` applied.
    pub store_seq: i64,
    /// The highest recording position (event index plus one) applied.
    pub recording_seq: i64,
    /// Milestone M2 (liveness lease and routing): written as `None` until
    /// then.
    pub route: Option<String>,
    pub alive: Option<bool>,
    pub runner_lease_until: Option<String>,
    pub manager_due_at: Option<String>,
    /// Raised by every write of the row (the migration's `version`): the
    /// compare-and-set of [`SessionWaitStateStore::replace_if_unchanged`]
    /// compares it. Set by the store; the value a caller passes is ignored.
    pub version: i64,
    /// When the row was last written (RFC 3339). Set by the store on every
    /// write; the value a caller passes is ignored.
    pub updated_at: String,
}

impl SessionWaitStateRecord {
    /// Whether `self` and `other` say the same of the session, every column
    /// but `fold` (the fold's own state, which readers of the projection
    /// never use and which can be large), `version` and `updated_at` (both
    /// set in SQL by [`SessionWaitStateStore::upsert_in_tx`], so a record a
    /// writer holds is behind on them). What the startup facts' watcher
    /// compares (HHP-M3). Written as a destructuring, so a new column must
    /// be placed here or among the excluded ones.
    pub fn same_projection(&self, other: &Self) -> bool {
        let Self {
            session_id,
            org_id,
            team_id,
            state,
            state_source,
            state_since,
            needs_input,
            kind,
            entered_at,
            question,
            request_id,
            wait_source,
            budget,
            counts,
            unobservable,
            sources,
            status,
            fold_version,
            origin,
            store_seq,
            recording_seq,
            route,
            alive,
            runner_lease_until,
            manager_due_at,
            fold: _,
            version: _,
            updated_at: _,
        } = self;
        *session_id == other.session_id
            && *org_id == other.org_id
            && *team_id == other.team_id
            && *state == other.state
            && *state_source == other.state_source
            && *state_since == other.state_since
            && *needs_input == other.needs_input
            && *kind == other.kind
            && *entered_at == other.entered_at
            && *question == other.question
            && *request_id == other.request_id
            && *wait_source == other.wait_source
            && *budget == other.budget
            && *counts == other.counts
            && *unobservable == other.unobservable
            && *sources == other.sources
            && *status == other.status
            && *fold_version == other.fold_version
            && *origin == other.origin
            && *store_seq == other.store_seq
            && *recording_seq == other.recording_seq
            && *route == other.route
            && *alive == other.alive
            && *runner_lease_until == other.runner_lease_until
            && *manager_due_at == other.manager_due_at
    }
}

/// The columns, in the order [`SessionWaitStateStore::upsert_in_tx`] binds
/// them (`updated_at` last).
const COLUMNS: &str = "session_id, org_id, team_id, state, state_source, state_since, \
    needs_input, kind, entered_at, question, request_id, budget, counts, unobservable, \
    sources, status, fold, fold_version, origin, store_seq, recording_seq, route, alive, \
    runner_lease_until, manager_due_at, wait_source, version, updated_at";

/// A session's row as a watch card and the by-id route's checks read it
/// ([`SessionWaitStateStore::card_rows`]).
#[derive(Debug, Clone)]
pub struct SessionCardRow {
    pub session_id: String,
    /// The stored status, as the wire names it.
    pub status: String,
    pub org_id: Option<String>,
    /// The owning team (`None`: an org-level session).
    pub team_id: Option<String>,
    /// When the session ended, as stored (`None`: it has not).
    pub ended_at: Option<String>,
    /// The session's wait row, when it has one.
    pub wait: Option<SessionWaitStateRecord>,
    /// The recording summary's stored usage fold, when it has one.
    pub usage_fold: Option<String>,
}

/// [`SessionWaitStateStore::on_row_written`]'s hook.
static ROW_WRITTEN: std::sync::OnceLock<fn(&SessionWaitStateRecord) -> u64> =
    std::sync::OnceLock::new();

/// How many ids one `IN (…)` lists: well under SQLite's default bound of 999
/// parameters (<https://www.sqlite.org/limits.html#max_variable_number>).
const IN_CHUNK: usize = 400;

/// The durable kinds (`session_events.kind`) of the events that open a wait
/// for the operator that outlives the agent (a question or permission gate,
/// a login request, an approval request): an ended session that holds one
/// may still be in the inbox, so the backfill replays it at start
/// ([`SessionWaitStateStore::operator_wait_check`], 0.6.18 HF-waitstate).
pub const OPERATOR_WAIT_EVENT_KINDS: [&str; 3] =
    ["agent_question", "login_required", "approval_required"];

/// The durable kind of the awaiting-input refinement, which opens a blocked
/// question when its `kind` is `question_pending`.
pub const AWAITING_INPUT_KIND_EVENT: &str = "session_awaiting_input_kind";

/// What [`SessionWaitStateStore::operator_wait_check`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatorWaitCheck {
    /// A stored event opens a wait for the operator.
    pub matched: bool,
    /// The session's event rows the check read.
    pub rows: u64,
}

/// Access to `session_wait_state` (module docs).
pub struct SessionWaitStateStore;

impl SessionWaitStateStore {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<SessionWaitStateRecord> {
        let origin: String = row.try_get("origin")?;
        Ok(SessionWaitStateRecord {
            session_id: row.try_get("session_id")?,
            org_id: row.try_get("org_id")?,
            team_id: row.try_get("team_id")?,
            state: row.try_get("state")?,
            state_source: row.try_get("state_source")?,
            state_since: row.try_get("state_since")?,
            needs_input: row.try_get::<i64, _>("needs_input")? != 0,
            kind: row.try_get("kind")?,
            entered_at: row.try_get("entered_at")?,
            question: row.try_get("question")?,
            request_id: row.try_get("request_id")?,
            wait_source: row.try_get("wait_source")?,
            budget: row.try_get("budget")?,
            counts: row.try_get("counts")?,
            unobservable: row.try_get("unobservable")?,
            sources: row.try_get("sources")?,
            status: row.try_get("status")?,
            fold: row.try_get("fold")?,
            fold_version: row.try_get("fold_version")?,
            // An origin this build does not know is read as `partial`, so the
            // backfill rebuilds the row rather than trusting it.
            origin: WaitStateOrigin::parse(&origin).unwrap_or(WaitStateOrigin::Partial),
            store_seq: row.try_get("store_seq")?,
            recording_seq: row.try_get("recording_seq")?,
            route: row.try_get("route")?,
            alive: row.try_get::<Option<i64>, _>("alive")?.map(|alive| alive != 0),
            runner_lease_until: row.try_get("runner_lease_until")?,
            manager_due_at: row.try_get("manager_due_at")?,
            version: row.try_get("version")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// The row of `session_id` inside the caller's transaction, locked
    /// against the session's other row writers until the transaction ends.
    ///
    /// On SQLite the caller's transaction must already hold the write lock
    /// (it wrote first, as an event append does), so no other writer can
    /// change the row before it commits. On PostgreSQL a transaction-scoped
    /// advisory lock on the session serializes the writers, including two
    /// that both find no row and would otherwise both create one.
    pub async fn get_in_tx(
        conn: &mut AnyConnection,
        session_id: &str,
    ) -> crate::Result<Option<SessionWaitStateRecord>> {
        if conn_is_postgres(conn) {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
                .bind(format!("session_wait_state:{session_id}"))
                .execute(&mut *conn)
                .await?;
        }
        let sql = portable_conn(
            conn,
            &format!("SELECT {COLUMNS} FROM session_wait_state WHERE session_id = ?"),
        );
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(&mut *conn).await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The card rows of `session_ids` in organization `org_id`'s read
    /// transaction on the database's read pool, one statement per
    /// [`IN_CHUNK`] ids (HHP-M6: a watch card of a session the hub holds no
    /// topic for, and the by-id route's checks before it, read this alone).
    /// Each row holds the session's stored status, organization and team,
    /// its wait row and its stored usage fold. An id without a session row
    /// is left out.
    pub async fn card_rows(
        db: &crate::Database,
        org_id: &str,
        session_ids: &[String],
    ) -> crate::Result<Vec<SessionCardRow>> {
        let wait_columns = COLUMNS
            .split(',')
            .map(|column| format!("w.{}", column.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut tx = db.begin_tenant_read_tx(org_id).await?;
        let mut rows = Vec::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable_conn(
                tx.as_mut(),
                &format!(
                    "SELECT s.id AS card_session_id, s.status AS card_status, \
                     CAST(s.org_id AS TEXT) AS card_org_id, CAST(s.team_id AS TEXT) AS card_team_id, \
                     CAST(s.ended_at AS TEXT) AS card_ended_at, \
                     r.usage_fold AS card_usage_fold, w.session_id AS card_wait_id, \
                     {wait_columns} \
                     FROM sessions s \
                     LEFT JOIN session_wait_state w ON w.session_id = s.id \
                     LEFT JOIN recording_summaries r ON r.session_id = s.id \
                     WHERE s.id IN ({placeholders})"
                ),
            );
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(id);
            }
            for row in query.fetch_all(tx.as_mut()).await? {
                let wait_id: Option<String> = row.try_get("card_wait_id")?;
                rows.push(SessionCardRow {
                    session_id: row.try_get("card_session_id")?,
                    status: row.try_get("card_status")?,
                    org_id: row.try_get("card_org_id")?,
                    team_id: row.try_get("card_team_id")?,
                    ended_at: row.try_get("card_ended_at")?,
                    usage_fold: row.try_get("card_usage_fold")?,
                    wait: if wait_id.is_some() {
                        Some(Self::map(&row)?)
                    } else {
                        None
                    },
                });
            }
        }
        tx.commit().await?;
        Ok(rows)
    }

    /// The card rows of `session_ids` as the ended-card cache compares them
    /// (HHP-M3, `ah-rest-server`'s `ended_cards`): on `pool` (the watcher's
    /// own read-only connection), of any organization, with the wait row
    /// read without its fold (the stored usage fold is read: it is the
    /// totals alone, about 200 bytes). One statement per [`IN_CHUNK`] ids.
    /// An id without a session row is left out.
    pub async fn card_marks(
        pool: &AnyPool,
        session_ids: &[String],
    ) -> crate::Result<Vec<SessionCardRow>> {
        let wait_columns = COLUMNS
            .split(", ")
            .map(|column| {
                if column == "fold" {
                    "'' AS fold".to_string()
                } else {
                    format!("w.{column}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut rows = Vec::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable(
                pool,
                &format!(
                    "SELECT s.id AS card_session_id, s.status AS card_status, \
                     CAST(s.org_id AS TEXT) AS card_org_id, CAST(s.team_id AS TEXT) AS card_team_id, \
                     CAST(s.ended_at AS TEXT) AS card_ended_at, \
                     w.session_id AS card_wait_id, r.usage_fold AS card_usage_fold, \
                     {wait_columns} \
                     FROM sessions s \
                     LEFT JOIN session_wait_state w ON w.session_id = s.id \
                     LEFT JOIN recording_summaries r ON r.session_id = s.id \
                     WHERE s.id IN ({placeholders})"
                ),
            )
            .await?;
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(id);
            }
            for row in query.fetch_all(pool).await? {
                let wait_id: Option<String> = row.try_get("card_wait_id")?;
                rows.push(SessionCardRow {
                    session_id: row.try_get("card_session_id")?,
                    status: row.try_get("card_status")?,
                    org_id: row.try_get("card_org_id")?,
                    team_id: row.try_get("card_team_id")?,
                    ended_at: row.try_get("card_ended_at")?,
                    usage_fold: row.try_get("card_usage_fold")?,
                    wait: if wait_id.is_some() {
                        Some(Self::map(&row)?)
                    } else {
                        None
                    },
                });
            }
        }
        Ok(rows)
    }

    /// Call `hook` with the session id of every row written through
    /// [`Self::upsert_in_tx`] from now on, before the write and whether or
    /// not its transaction commits (HHP-M6: a reader that trusts a row it
    /// read earlier drops it and reads the row again). The hook returns the
    /// write's number, which [`Self::upsert_in_tx`] returns, so a writer
    /// can hand the row back once its transaction committed. The first hook
    /// set is kept.
    pub fn on_row_written(hook: fn(&SessionWaitStateRecord) -> u64) {
        let _ = ROW_WRITTEN.set(hook);
    }

    /// Write `record`, replacing the session's row, inside the caller's
    /// transaction. `updated_at` is set to the database's now.
    pub async fn upsert_in_tx(
        conn: &mut AnyConnection,
        record: &SessionWaitStateRecord,
    ) -> crate::Result<u64> {
        let written = ROW_WRITTEN.get().map_or(0, |hook| hook(record));
        let now = crate::db_time::db_now_conn(conn).await?;
        // `version` only grows, across a delete and a re-insert too: an
        // update takes the larger of the old value plus one and now in
        // microseconds, an insert takes now, so a row created again after a
        // delete has a version above any the deleted row had.
        let updates = COLUMNS
            .split(", ")
            .filter(|column| *column != "session_id")
            .map(|column| match column {
                "version" => {
                    "version = CASE WHEN session_wait_state.version + 1 > excluded.version \
                     THEN session_wait_state.version + 1 ELSE excluded.version END"
                        .to_string()
                }
                column => format!("{column} = excluded.{column}"),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let now_micros = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros(),
        )
        .unwrap_or(i64::MAX);
        let placeholders = vec!["?"; COLUMNS.split(", ").count()].join(", ");
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO session_wait_state ({COLUMNS}) VALUES ({placeholders}) \
                 ON CONFLICT (session_id) DO UPDATE SET {updates}"
            ),
        );
        sqlx::query(&sql)
            .bind(&record.session_id)
            .bind(&record.org_id)
            .bind(&record.team_id)
            .bind(&record.state)
            .bind(&record.state_source)
            .bind(record.state_since)
            .bind(i64::from(record.needs_input))
            .bind(&record.kind)
            .bind(&record.entered_at)
            .bind(&record.question)
            .bind(&record.request_id)
            .bind(&record.budget)
            .bind(&record.counts)
            .bind(&record.unobservable)
            .bind(&record.sources)
            .bind(&record.status)
            .bind(&record.fold)
            .bind(record.fold_version)
            .bind(record.origin.as_str())
            .bind(record.store_seq)
            .bind(record.recording_seq)
            .bind(&record.route)
            .bind(record.alive.map(i64::from))
            .bind(&record.runner_lease_until)
            .bind(&record.manager_due_at)
            .bind(&record.wait_source)
            .bind(now_micros)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(written)
    }

    /// Mark the row of `session_id`, if it has one, `partial` inside the
    /// caller's transaction, raising its version: its event stream applied
    /// something out of order or not at all, so the backfill rebuilds it, and
    /// a writer that read it before (the recording maintainer, a backfill
    /// replay) cannot write its older origin back. Returns whether a row was
    /// marked; a session with no row needs no mark (the backfill builds it).
    pub async fn mark_partial_in_tx(
        conn: &mut AnyConnection,
        session_id: &str,
    ) -> crate::Result<bool> {
        let now_micros = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros(),
        )
        .unwrap_or(i64::MAX);
        let sql = portable_conn(
            conn,
            "UPDATE session_wait_state SET origin = 'partial', \
             version = CASE WHEN version + 1 > ? THEN version + 1 ELSE ? END \
             WHERE session_id = ?",
        );
        let done = sqlx::query(&sql)
            .bind(now_micros)
            .bind(now_micros)
            .bind(session_id)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// [`Self::mark_partial_in_tx`] in a transaction of its own.
    pub async fn mark_partial(pool: &AnyPool, session_id: &str) -> crate::Result<bool> {
        let mut tx = Self::begin_write(pool).await?;
        let marked = Self::mark_partial_in_tx(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok(marked)
    }

    /// Remove the row of `session_id` inside the caller's transaction.
    pub async fn delete_in_tx(conn: &mut AnyConnection, session_id: &str) -> crate::Result<()> {
        let sql = portable_conn(conn, "DELETE FROM session_wait_state WHERE session_id = ?");
        sqlx::query(&sql).bind(session_id).execute(&mut *conn).await?;
        Ok(())
    }

    /// Open a transaction that will write `session_wait_state`, taking the
    /// write lock first on SQLite: a deferred transaction that reads before
    /// it writes pins a snapshot a concurrent commit makes unpromotable, and
    /// its write then fails with `SQLITE_BUSY` whatever the busy timeout
    /// (<https://www.sqlite.org/rescode.html#busy_snapshot>;
    /// specs/State-Persistence.md, "A transaction that will write must write
    /// first").
    pub async fn begin_write(
        pool: &AnyPool,
    ) -> crate::Result<sqlx::Transaction<'static, sqlx::Any>> {
        let mut tx = pool.begin().await?;
        if !conn_is_postgres(&mut tx) {
            sqlx::query("UPDATE session_wait_state SET store_seq = store_seq WHERE 1 = 0")
                .execute(&mut *tx)
                .await?;
        }
        Ok(tx)
    }

    /// The row of `session_id`.
    pub async fn get(
        pool: &AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<SessionWaitStateRecord>> {
        let sql = portable(
            pool,
            &format!("SELECT {COLUMNS} FROM session_wait_state WHERE session_id = ?"),
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(pool).await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The event times `session_id`'s row carries, without the rest of it:
    /// its state's start (`state_since`, milliseconds since the Unix epoch)
    /// and its wait's start (`entered_at`, RFC 3339), each `None` when the
    /// fold knows none. The cache-warmth tracker's last activity of an open
    /// session (production 0.6.18 HF-cold-open2). Not `updated_at`: that is
    /// when the row was WRITTEN, and a backfill or a lazy derive writes an
    /// idle session's row now, which made it look active (HF-cold-open).
    pub async fn event_times_of(
        pool: &AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<(Option<i64>, Option<String>)>> {
        let sql = portable(
            pool,
            "SELECT state_since, entered_at FROM session_wait_state WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(pool).await?;
        row.map(|row| -> crate::Result<_> {
            Ok((
                row.try_get::<Option<i64>, _>("state_since")?,
                row.try_get::<Option<String>, _>("entered_at")?,
            ))
        })
        .transpose()
    }

    /// The rows of `session_ids` that exist, in no particular order.
    pub async fn get_many(
        pool: &AnyPool,
        session_ids: &[String],
    ) -> crate::Result<Vec<SessionWaitStateRecord>> {
        let mut records = Vec::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable(
                pool,
                &format!(
                    "SELECT {COLUMNS} FROM session_wait_state WHERE session_id IN ({placeholders})"
                ),
            )
            .await?;
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(id);
            }
            for row in query.fetch_all(pool).await? {
                records.push(Self::map(&row)?);
            }
        }
        Ok(records)
    }

    /// [`Self::get_many`] without the `fold` column (read as empty): what a
    /// reader that compares the rows' projections reads, with no fold text
    /// (which can be large). One statement per [`IN_CHUNK`] ids (HHP-M3:
    /// the startup facts' watcher, `ah-rest-server`'s `wait_facts_watch`).
    pub async fn get_many_projected(
        pool: &AnyPool,
        session_ids: &[String],
    ) -> crate::Result<Vec<SessionWaitStateRecord>> {
        let columns = COLUMNS
            .split(", ")
            .map(|column| {
                if column == "fold" {
                    "'' AS fold"
                } else {
                    column
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut records = Vec::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable(
                pool,
                &format!(
                    "SELECT {columns} FROM session_wait_state WHERE session_id IN ({placeholders})"
                ),
            )
            .await?;
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(id);
            }
            for row in query.fetch_all(pool).await? {
                records.push(Self::map(&row)?);
            }
        }
        Ok(records)
    }

    /// The rows that need input, of `org_id` when given, oldest wait first.
    /// Served by the `(org_id, needs_input, entered_at)` index.
    pub async fn waiting(
        pool: &AnyPool,
        org_id: Option<&str>,
    ) -> crate::Result<Vec<SessionWaitStateRecord>> {
        let rows = match org_id {
            Some(org_id) => {
                let sql = portable(
                    pool,
                    &format!(
                        "SELECT {COLUMNS} FROM session_wait_state \
                         WHERE org_id = ? AND needs_input = 1 ORDER BY entered_at"
                    ),
                )
                .await?;
                sqlx::query(&sql).bind(org_id).fetch_all(pool).await?
            }
            None => {
                let sql = portable(
                    pool,
                    &format!(
                        "SELECT {COLUMNS} FROM session_wait_state \
                         WHERE needs_input = 1 ORDER BY entered_at"
                    ),
                )
                .await?;
                sqlx::query(&sql).fetch_all(pool).await?
            }
        };
        rows.iter().map(Self::map).collect()
    }

    /// The rows that need input of `org_id`, and with `with_unscoped` also
    /// those recorded without an organization (a single-user server's
    /// sessions recorded without a tenant), oldest wait first. Each part is a
    /// range of the `(org_id, needs_input, entered_at)` index, so the read
    /// costs the waiting rows and never the table: [`Self::waiting`] without
    /// an organization cannot use that index and reads every session's row
    /// (Hub Hot-Path Performance HHP-M3, L6).
    pub async fn waiting_in_scope(
        pool: &AnyPool,
        org_id: &str,
        with_unscoped: bool,
    ) -> crate::Result<Vec<SessionWaitStateRecord>> {
        let mut records = Self::waiting(pool, Some(org_id)).await?;
        if with_unscoped {
            let sql = portable(
                pool,
                &format!(
                    "SELECT {COLUMNS} FROM session_wait_state \
                     WHERE org_id IS NULL AND needs_input = 1 ORDER BY entered_at"
                ),
            )
            .await?;
            for row in sqlx::query(&sql).fetch_all(pool).await? {
                records.push(Self::map(&row)?);
            }
            records.sort_by(|a, b| a.entered_at.cmp(&b.entered_at));
        }
        Ok(records)
    }

    /// The backfill's next batch: up to `limit` ids of sessions of the
    /// `sessions` table that have no row, or whose row is `partial` or was
    /// written by a fold version other than `current_fold_version`, newest
    /// session first. Recording-only sessions are not in `sessions`; the
    /// caller finds those itself.
    pub async fn missing_or_stale(
        pool: &AnyPool,
        limit: i64,
        current_fold_version: i64,
    ) -> crate::Result<Vec<String>> {
        let sql = portable(
            pool,
            "SELECT s.id AS session_id FROM sessions s \
             LEFT JOIN session_wait_state w ON w.session_id = s.id \
             WHERE w.session_id IS NULL OR w.origin = 'partial' OR w.fold_version <> ? \
             ORDER BY s.started_at DESC, s.id DESC LIMIT ?",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(current_fold_version).bind(limit).fetch_all(pool).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// [`Self::missing_or_stale`], among the sessions whose `status` is one
    /// of `statuses` (their stored spelling) only: the backfill's first pick,
    /// the active sessions, before the history. Served by the
    /// `(org_id, status)` index when the active sessions are few.
    pub async fn missing_or_stale_in_statuses(
        pool: &AnyPool,
        statuses: &[String],
        limit: i64,
        current_fold_version: i64,
    ) -> crate::Result<Vec<String>> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; statuses.len()].join(", ");
        let sql = portable(
            pool,
            &format!(
                "SELECT s.id AS session_id FROM sessions s \
                 LEFT JOIN session_wait_state w ON w.session_id = s.id \
                 WHERE s.status IN ({placeholders}) \
                 AND (w.session_id IS NULL OR w.origin = 'partial' OR w.fold_version <> ?) \
                 ORDER BY s.started_at DESC, s.id DESC LIMIT ?"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql);
        for status in statuses {
            query = query.bind(status);
        }
        let rows = query.bind(current_fold_version).bind(limit).fetch_all(pool).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// The compare-and-set of a writer that read the row, worked from it
    /// (the backfill replaying the session's history, the recording
    /// maintainer folding new blocks) and writes `record` back: written only
    /// when the row is still the one it read, `expected_version` (`None`: it
    /// read no row and there still is none), and the session still exists (a
    /// `sessions` row or a recording summary), so a live event, a status
    /// change, a re-import's reset or a deletion that came in between is never
    /// overwritten, and a deleted session is not given a row again. Returns
    /// whether the row was written; the writer tries again later.
    pub async fn replace_if_unchanged(
        pool: &AnyPool,
        record: &SessionWaitStateRecord,
        expected_version: Option<i64>,
    ) -> crate::Result<bool> {
        let mut tx = Self::begin_write(pool).await?;
        let written = Self::replace_if_unchanged_in_tx(&mut tx, record, expected_version).await?;
        if written {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(written)
    }

    /// [`Self::replace_if_unchanged`] inside the caller's transaction (opened
    /// with [`Self::begin_write`]), for a writer that writes more in the same
    /// transaction (the maintainer's recording summary) or reads more there
    /// before it builds `record`. Writes nothing and returns `false` when the
    /// row changed; the caller then rolls back.
    pub async fn replace_if_unchanged_in_tx(
        conn: &mut AnyConnection,
        record: &SessionWaitStateRecord,
        expected_version: Option<i64>,
    ) -> crate::Result<bool> {
        let current = Self::get_in_tx(conn, &record.session_id).await?;
        if current.as_ref().map(|row| row.version) != expected_version {
            return Ok(false);
        }
        let known_sql = portable_conn(
            conn,
            "SELECT (SELECT COUNT(*) FROM sessions WHERE id = ?) \
                  + (SELECT COUNT(*) FROM recording_summaries WHERE session_id = ?) AS known",
        );
        let known: i64 = sqlx::query(&known_sql)
            .bind(&record.session_id)
            .bind(&record.session_id)
            .fetch_one(&mut *conn)
            .await?
            .try_get("known")?;
        if known == 0 {
            return Ok(false);
        }
        Self::upsert_in_tx(conn, record).await?;
        Ok(true)
    }

    /// The backfill's next batch of sessions that exist only as a recording:
    /// up to `limit` ids of `recording_summaries` with no `sessions` row whose
    /// wait-state row is missing, `partial` or of a fold version other than
    /// `current_fold_version`, newest recording first. The complement of
    /// [`Self::missing_or_stale`], which lists the `sessions` table's.
    pub async fn recording_only_missing_or_stale(
        pool: &AnyPool,
        limit: i64,
        current_fold_version: i64,
    ) -> crate::Result<Vec<String>> {
        let sql = portable(
            pool,
            "SELECT r.session_id AS session_id FROM recording_summaries r \
             LEFT JOIN sessions s ON s.id = r.session_id \
             LEFT JOIN session_wait_state w ON w.session_id = r.session_id \
             WHERE s.id IS NULL \
               AND (w.session_id IS NULL OR w.origin = 'partial' OR w.fold_version <> ?) \
             ORDER BY r.recording_modified_ms DESC, r.session_id DESC LIMIT ?",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(current_fold_version).bind(limit).fetch_all(pool).await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// [`Self::missing_or_stale`] among the sessions that ended at or after
    /// `since` (`sessions.ended_at`, RFC 3339 as the store writes it), and
    /// every session whose row is `partial` (a delivery marked it, so it moved
    /// just now), most recently ended first: the backfill's second pick, the
    /// sessions within the prompt cache's lifetime (0.6.18 HF-waitstate).
    pub async fn missing_or_stale_ended_since(
        pool: &AnyPool,
        since: &str,
        limit: i64,
        current_fold_version: i64,
    ) -> crate::Result<Vec<String>> {
        let sql = portable(
            pool,
            "SELECT s.id AS session_id FROM sessions s \
             LEFT JOIN session_wait_state w ON w.session_id = s.id \
             WHERE (s.ended_at >= ? \
                    AND (w.session_id IS NULL OR w.origin = 'partial' OR w.fold_version <> ?)) \
                OR w.origin = 'partial' \
             ORDER BY s.ended_at DESC, s.id DESC LIMIT ?",
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(since)
            .bind(current_fold_version)
            .bind(limit)
            .fetch_all(pool)
            .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// One page of [`Self::missing_or_stale_in_statuses`] in a sweep: the
    /// sessions after `after` (the last page's last `(started_at, id)`) in
    /// the same newest-first order, each with its `started_at`, so a sweep
    /// over many sessions reads each once (0.6.18 HF-waitstate: the check of
    /// the old completed and failed sessions for an operator wait).
    pub async fn missing_or_stale_in_statuses_after(
        pool: &AnyPool,
        statuses: &[String],
        after: Option<(&str, &str)>,
        limit: i64,
        current_fold_version: i64,
    ) -> crate::Result<Vec<(String, String)>> {
        Self::missing_or_stale_ended_before_after(
            pool,
            statuses,
            None,
            after,
            limit,
            current_fold_version,
        )
        .await
    }

    /// [`Self::missing_or_stale_in_statuses_after`] among the sessions that
    /// ended before `ended_before` (RFC 3339) or have no end recorded, when
    /// given: the sweep over the OLD ended sessions leaves the ones that
    /// ended within the prompt cache's lifetime to their own replay (0.6.18
    /// HF-waitstate2).
    pub async fn missing_or_stale_ended_before_after(
        pool: &AnyPool,
        statuses: &[String],
        ended_before: Option<&str>,
        after: Option<(&str, &str)>,
        limit: i64,
        current_fold_version: i64,
    ) -> crate::Result<Vec<(String, String)>> {
        if statuses.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; statuses.len()].join(", ");
        let after_clause = if after.is_some() {
            "AND (s.started_at < ? OR (s.started_at = ? AND s.id < ?)) "
        } else {
            ""
        };
        let ended_clause = if ended_before.is_some() {
            "AND (s.ended_at IS NULL OR s.ended_at < ?) "
        } else {
            ""
        };
        let sql = portable(
            pool,
            &format!(
                "SELECT s.id AS session_id, s.started_at AS started_at FROM sessions s \
                 LEFT JOIN session_wait_state w ON w.session_id = s.id \
                 WHERE s.status IN ({placeholders}) \
                 AND (w.session_id IS NULL OR w.origin = 'partial' OR w.fold_version <> ?) \
                 {ended_clause}{after_clause}\
                 ORDER BY s.started_at DESC, s.id DESC LIMIT ?"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql);
        for status in statuses {
            query = query.bind(status);
        }
        query = query.bind(current_fold_version);
        if let Some(ended_before) = ended_before {
            query = query.bind(ended_before);
        }
        if let Some((started_at, id)) = after {
            query = query.bind(started_at).bind(started_at).bind(id);
        }
        let rows = query.bind(limit).fetch_all(pool).await?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.try_get::<String, _>("session_id")?,
                    row.try_get::<String, _>("started_at")?,
                ))
            })
            .collect()
    }

    /// How many sessions of the `sessions` table whose `status` is one of
    /// `statuses` have no row, a `partial` one or one of another fold version:
    /// the work a sweep over them starts with (0.6.18 HF-waitstate2, its
    /// progress gauge).
    pub async fn count_missing_or_stale_in_statuses(
        pool: &AnyPool,
        statuses: &[String],
        ended_before: &str,
        current_fold_version: i64,
    ) -> crate::Result<i64> {
        if statuses.is_empty() {
            return Ok(0);
        }
        let placeholders = vec!["?"; statuses.len()].join(", ");
        let sql = portable(
            pool,
            &format!(
                "SELECT COUNT(*) AS pending FROM sessions s \
                 LEFT JOIN session_wait_state w ON w.session_id = s.id \
                 WHERE s.status IN ({placeholders}) \
                 AND (w.session_id IS NULL OR w.origin = 'partial' OR w.fold_version <> ?) \
                 AND (s.ended_at IS NULL OR s.ended_at < ?)"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql);
        for status in statuses {
            query = query.bind(status);
        }
        let row = query.bind(current_fold_version).bind(ended_before).fetch_one(pool).await?;
        Ok(row.try_get("pending")?)
    }

    /// Whether `session_id`'s stored events (`session_events`) include one
    /// that opens a wait for the operator ([`OPERATOR_WAIT_EVENT_KINDS`], or
    /// an awaiting-input refinement of kind `question_pending`), and how many
    /// event rows the check read: the check that decides, once per session,
    /// whether an old ended session's history is replayed or its row comes
    /// from its status (0.6.18 HF-waitstate). Read through the session's
    /// primary-key range, one session at a time; it reads each row's `kind`
    /// (the leaf record, never an overflow page) and a `payload` only for the
    /// awaiting-input refinement. A session whose events are only in its
    /// recording has none here.
    pub async fn operator_wait_check(
        pool: &AnyPool,
        session_id: &str,
    ) -> crate::Result<OperatorWaitCheck> {
        let kinds = OPERATOR_WAIT_EVENT_KINDS
            .iter()
            .map(|kind| format!("'{kind}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = portable(
            pool,
            &format!(
                "SELECT COUNT(*) AS event_rows, \
                        COALESCE(MAX(CASE WHEN kind IN ({kinds}) THEN 1 \
                                          WHEN kind = '{AWAITING_INPUT_KIND_EVENT}' \
                                               AND payload LIKE '%\"question_pending\"%' THEN 1 \
                                          ELSE 0 END), 0) AS matched \
                 FROM session_events WHERE session_id = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_one(pool).await?;
        let rows: i64 = row.try_get("event_rows")?;
        let matched: i64 = row.try_get("matched")?;
        Ok(OperatorWaitCheck {
            matched: matched != 0,
            rows: u64::try_from(rows).unwrap_or(0),
        })
    }

    /// The bytes a read of one `session_events` row costs, estimated from the
    /// database's size over the table's highest rowid (both read in O(1) /
    /// O(log n)), clamped to one leaf record (128 B to 4 KiB): what the
    /// operator-wait check's pace budgets per row read. `None` on PostgreSQL
    /// or an empty table.
    pub async fn event_row_bytes_estimate(pool: &AnyPool) -> crate::Result<Option<u64>> {
        if crate::db_time::backend_is_postgres(pool).await? {
            return Ok(None);
        }
        let page_count: i64 = sqlx::query_scalar("PRAGMA page_count").fetch_one(pool).await?;
        let page_size: i64 = sqlx::query_scalar("PRAGMA page_size").fetch_one(pool).await?;
        let max_rowid: Option<i64> = sqlx::query_scalar("SELECT MAX(rowid) FROM session_events")
            .fetch_one(pool)
            .await?;
        let Some(rows) = max_rowid.filter(|rows| *rows > 0) else {
            return Ok(None);
        };
        let bytes = page_count.saturating_mul(page_size) / rows;
        Ok(Some(u64::try_from(bytes.clamp(128, 4096)).unwrap_or(4096)))
    }

    /// [`Self::recording_only_missing_or_stale`] among the recordings
    /// modified at or after `since_ms` (milliseconds since the epoch): the
    /// recording-only sessions within the prompt cache's lifetime, which the
    /// backfill derives eagerly; older ones are derived on their first read
    /// (0.6.18 HF-waitstate).
    pub async fn recording_only_missing_or_stale_since(
        pool: &AnyPool,
        since_ms: i64,
        limit: i64,
        current_fold_version: i64,
    ) -> crate::Result<Vec<String>> {
        let sql = portable(
            pool,
            "SELECT r.session_id AS session_id FROM recording_summaries r \
             LEFT JOIN sessions s ON s.id = r.session_id \
             LEFT JOIN session_wait_state w ON w.session_id = r.session_id \
             WHERE s.id IS NULL AND r.recording_modified_ms >= ? \
               AND (w.session_id IS NULL OR w.origin = 'partial' OR w.fold_version <> ?) \
             ORDER BY r.recording_modified_ms DESC, r.session_id DESC LIMIT ?",
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(since_ms)
            .bind(current_fold_version)
            .bind(limit)
            .fetch_all(pool)
            .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// How far the rows are from covering every session the server knows (a
    /// `sessions` row or a recording summary): `total` such sessions, `done`
    /// those with a complete row of `current_fold_version`, and `unknown`
    /// those with no row or a `partial` one. A row of an older fold version
    /// is neither done (the backfill refolds it) nor unknown (it is read as
    /// it is meanwhile).
    pub async fn progress(
        pool: &AnyPool,
        current_fold_version: i64,
    ) -> crate::Result<WaitStateProgress> {
        let sql = portable(
            pool,
            "SELECT COUNT(*) AS total, \
                    COALESCE(SUM(CASE WHEN w.session_id IS NOT NULL AND w.origin <> 'partial' \
                                       AND w.fold_version = ? THEN 1 ELSE 0 END), 0) AS done, \
                    COALESCE(SUM(CASE WHEN w.session_id IS NULL OR w.origin = 'partial' \
                                      THEN 1 ELSE 0 END), 0) AS unknown \
             FROM (SELECT id AS session_id FROM sessions \
                   UNION SELECT session_id FROM recording_summaries) known \
             LEFT JOIN session_wait_state w ON w.session_id = known.session_id",
        )
        .await?;
        let row = sqlx::query(&sql).bind(current_fold_version).fetch_one(pool).await?;
        let count = |column: &str| -> crate::Result<u64> {
            let value: i64 = row.try_get(column)?;
            Ok(u64::try_from(value).unwrap_or_default())
        };
        Ok(WaitStateProgress {
            total: count("total")?,
            done: count("done")?,
            unknown: count("unknown")?,
        })
    }

    /// The rows whose `status` is not the `sessions` row's status now, with
    /// that status: a status some writer put in the `sessions` table without
    /// going through the row (the daemon's own status writes, a start-up
    /// reconciliation). `session_ids` narrows the check; `None` checks every
    /// row. Sessions without a `sessions` row (recording-only) never drift.
    pub async fn status_drift(
        pool: &AnyPool,
        session_ids: Option<&[String]>,
    ) -> crate::Result<Vec<StatusDrift>> {
        const SELECT: &str = "SELECT w.session_id AS session_id, w.status AS row_status, \
             s.status AS session_status FROM session_wait_state w \
             JOIN sessions s ON s.id = w.session_id \
             WHERE (w.status IS NULL OR w.status <> s.status)";
        let map = |row: &sqlx::any::AnyRow| -> crate::Result<StatusDrift> {
            Ok(StatusDrift {
                session_id: row.try_get("session_id")?,
                row_status: row.try_get("row_status")?,
                session_status: row.try_get("session_status")?,
            })
        };
        let Some(session_ids) = session_ids else {
            let sql = portable(pool, SELECT).await?;
            return sqlx::query(&sql).fetch_all(pool).await?.iter().map(map).collect();
        };
        let mut drift = Vec::new();
        for chunk in session_ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable(
                pool,
                &format!("{SELECT} AND w.session_id IN ({placeholders})"),
            )
            .await?;
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(id);
            }
            for row in query.fetch_all(pool).await? {
                drift.push(map(&row)?);
            }
        }
        Ok(drift)
    }

    /// The `sessions` table's status of each of `session_ids` that has a
    /// row, by id: one statement per [`IN_CHUNK`] ids, each a search of the
    /// primary key (REST-Service/API.md HPA-AREQ4: the inbox re-projects the
    /// rows it shows with these, so it agrees with the list and the detail at
    /// once, whatever another writer did to the status behind the roster).
    ///
    /// On the caller's connection: the inbox reads it in the tenant read
    /// transaction it reads the rows' handles in, one read-pool connection.
    pub async fn session_statuses_on(
        conn: &mut sqlx::AnyConnection,
        session_ids: &[String],
    ) -> crate::Result<std::collections::HashMap<String, String>> {
        let mut statuses = std::collections::HashMap::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(IN_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable_conn(
                conn,
                &format!("SELECT id, status FROM sessions WHERE id IN ({placeholders})"),
            );
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(id);
            }
            for row in query.fetch_all(&mut *conn).await? {
                statuses.insert(row.try_get("id")?, row.try_get("status")?);
            }
        }
        Ok(statuses)
    }

    /// Remove the row of `session_id`, if any.
    pub async fn delete(pool: &AnyPool, session_id: &str) -> crate::Result<()> {
        let sql = portable(pool, "DELETE FROM session_wait_state WHERE session_id = ?").await?;
        sqlx::query(&sql).bind(session_id).execute(pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! The hook's transaction contract, against a real SQLite database
    //! migrated from genesis, through the production append paths. The hook
    //! here is a small one that writes a real row through this store and then
    //! fails: the REST fold is not visible from this crate, and what is under
    //! test is the transaction, not the fold.

    use std::io::Write as _;
    use std::sync::Arc;

    use super::*;
    use crate::{
        AppendedSessionEvent, Database, SessionDeliveryEvent, SessionDeliveryStore,
        SessionEventHook, SessionEventStore,
    };

    /// Writes the session's row, then fails.
    struct FailingHook;

    #[async_trait::async_trait]
    impl SessionEventHook for FailingHook {
        async fn after_append(
            &self,
            conn: &mut AnyConnection,
            event: AppendedSessionEvent<'_>,
        ) -> crate::Result<()> {
            let row = SessionWaitStateRecord {
                session_id: event.session_id.to_string(),
                org_id: None,
                team_id: None,
                state: Some(event.kind.to_string()),
                state_source: None,
                state_since: None,
                needs_input: false,
                kind: None,
                entered_at: None,
                question: None,
                request_id: None,
                wait_source: None,
                budget: None,
                counts: None,
                unobservable: None,
                sources: None,
                status: None,
                fold: "{}".to_string(),
                fold_version: 1,
                origin: WaitStateOrigin::Partial,
                store_seq: event.seq,
                recording_seq: 0,
                route: None,
                alive: None,
                runner_lease_until: None,
                manager_due_at: None,
                version: 0,
                updated_at: String::new(),
            };
            SessionWaitStateStore::upsert_in_tx(conn, &row).await?;
            Err(crate::Error::generic("the wait-state write failed"))
        }
    }

    async fn events_of(db: &Database, session_id: &str) -> usize {
        SessionEventStore::new(db.pool())
            .read_after(session_id, 0)
            .await
            .expect("read events")
            .len()
    }

    async fn row_of(db: &Database, session_id: &str) -> Option<SessionWaitStateRecord> {
        SessionWaitStateStore::get(db.pool(), session_id).await.expect("read row")
    }

    /// M16: an append whose wait-state write fails stores neither the event
    /// nor the row, on every append path (`append`, `append_fenced`, the
    /// delivery journal's projection append), and the store stays usable.
    #[tokio::test]
    async fn test_failed_wait_state_write_rolls_back_the_event() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-local-db-wait-state-rollback-{}.log",
            uuid::Uuid::new_v4()
        ));
        let mut log = std::fs::File::create(&log_path).expect("log file");
        let db = Database::open_in_memory().await.expect("open database");
        let failing: crate::SharedSessionEventHook = Arc::new(FailingHook);

        let appended = SessionEventStore::new(db.pool())
            .with_hook(Some(failing.clone()))
            .append("s-append", "status", Some("{}"))
            .await;
        writeln!(log, "append={appended:?}").expect("log");
        assert!(
            appended.is_err(),
            "the write's error fails the append (log: {})",
            log_path.display()
        );
        assert_eq!(
            events_of(&db, "s-append").await,
            0,
            "the event is rolled back"
        );
        assert!(
            row_of(&db, "s-append").await.is_none(),
            "the row is rolled back"
        );

        let fenced = SessionEventStore::new(db.pool())
            .with_hook(Some(failing.clone()))
            .append_fenced("cell", "shard", 1, "s-fenced", "log", None)
            .await;
        writeln!(log, "append_fenced={fenced:?}").expect("log");
        assert!(fenced.is_err());
        assert_eq!(events_of(&db, "s-fenced").await, 0);
        assert!(row_of(&db, "s-fenced").await.is_none());

        sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, 'running', ?)")
            .bind("s-projection")
            .bind("2026-11-17T00:00:00Z")
            .execute(db.pool())
            .await
            .expect("seed session");
        let projected = SessionDeliveryStore::new(db.pool())
            .with_hook(Some(failing))
            .append_projection_event_once(
                "s-projection",
                "projection-1",
                0,
                &SessionDeliveryEvent {
                    kind: "user_input".to_string(),
                    payload: "{}".to_string(),
                },
            )
            .await;
        writeln!(log, "projection={projected:?}").expect("log");
        assert!(projected.is_err());
        assert_eq!(events_of(&db, "s-projection").await, 0);
        assert!(row_of(&db, "s-projection").await.is_none());

        // The store is still usable: the next append, without the failing
        // write, takes seq 1.
        let seq = SessionEventStore::new(db.pool()).append("s-append", "status", None).await;
        assert_eq!(seq.expect("append"), 1);
    }
}
