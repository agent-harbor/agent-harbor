// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The persisted per-session wait state (`session_wait_state`;
//! specs/Session-Activity-States.md, design note "a session's wait state from
//! live signals, persisted per session" §6.2 and §6a, milestone M1).
//!
//! Today the session list, the session detail and the inbox each fold a
//! session's events into its wait ([`WaitFold`]) over different inputs, kept
//! in different places, so they can disagree, and the inbox replays every
//! session's history after each restart. M1 keeps ONE row per session
//! instead: the fold, the projection of the fold (what a reader shows) and
//! the status it was projected with. Each event that reaches the server
//! advances the row as it is stored, and readers copy the row's columns:
//! they never fold and never re-apply a status, so they agree by
//! construction.
//!
//! This module is that write path:
//!
//! * [`WaitStateRow`]: a row as the server reads it, with its
//!   [`ah_local_db::SessionWaitStateRecord`] form.
//! * [`advance`]: the row plus one event gives the next row. Each event
//!   stream has its own high-water mark, the **seq guard**: a store event
//!   (`session_events.seq`) at or below `store_seq`, or a recording event
//!   (its ordinal in the file) at or below `recording_seq`, is ignored, so a
//!   replayed or re-delivered event never moves the row backwards.
//! * **One ordered stream per server.** A server that keeps recordings
//!   mirrors every event its store appends, and every delivery, into the
//!   session's `events.ahr`, which also holds what only the recording has
//!   (the daemon's local recorder, uploaded frames). There the file is the
//!   session's one ordered stream: the recording-summary maintainer advances
//!   the row from it, in file order ([`advance_recording_in_tx`], in the
//!   transaction that writes the recording's summary), and the store's hook
//!   is off. A server without recordings has SQL as its one stream:
//!   [`WaitStateHook`] advances the row inside the transaction of every
//!   `session_events` append. Applying both copies of an event, on two
//!   streams whose orders differ, re-opened released waits (review finding
//!   H1 of milestone M16).
//! * [`set_status`]: a status change without an event re-projects the row
//!   ([`set_status_now`], [`catch_up_statuses`] for status writes made
//!   outside this server's store).
//! * [`create_live`], [`delete`]: creation and deletion.
//!
//! Only events [`WaitFold::is_relevant`] calls relevant change the fold, and
//! only they touch the row. Skipping the others leaves the marks lower than
//! "every event applied", which is still sound: the guard only has to refuse
//! a relevant event already applied, and every relevant event applied set its
//! stream's mark to at least its own position.
//!
//! Only a single-user deployment keeps rows ([`kept_on`]): on a multi-tenant
//! (hosted) PostgreSQL database both serving logins append session events,
//! and they hold no authority on the table until its grants are designed
//! (`UNSERVED_TENANT_TABLES` in `ah-migrate`).

use std::sync::Arc;

use ah_local_db::{
    AppendedSessionEvent, SessionEventHook, SessionWaitStateRecord, SessionWaitStateStore,
    SharedSessionEventHook, WaitStateOrigin,
};
use ah_rest_api_contract::types::SessionActivity;
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use chrono::SecondsFormat;
use sqlx::Row;

use crate::inbox::{WaitFold, Waiting};

/// Whether a server configured by `config` keeps the rows: a single-user
/// deployment only (module docs). Every writer outside the session store's
/// hook checks this; the store itself is configured with it
/// (`DatabaseSessionStore::with_wait_state`).
pub fn kept_on(config: &crate::config::ServerConfig) -> bool {
    config.deployment_mode == crate::config::DeploymentMode::SingleUser
}

/// The version of the fold's rules and of what a row holds. Raise it when
/// [`WaitFold::apply`], [`WaitFold::project`] or the row's columns change:
/// the backfill then refolds every row of an older version.
pub const WAIT_FOLD_VERSION: i64 = 1;

/// The event stream an event came from; each has its own high-water mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// `session_events`, positioned by its `seq`.
    Store,
    /// A session's recording (`events.ahr`), positioned by the record's
    /// ordinal among the file's agent events, from 1
    /// ([`crate::ahr_events::visit_block_summary_and_wait_events`]): the
    /// file's order, which every writer appends to under the session's events
    /// lock. Not the record's `event_idx`, which writers choose and can
    /// repeat (review finding H2 of milestone M16).
    Recording,
}

/// One session's wait-state row, as the server reads and writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct WaitStateRow {
    pub session_id: String,
    pub org_id: Option<String>,
    pub team_id: Option<String>,
    /// The fold the next event is applied to.
    pub fold: WaitFold,
    pub fold_version: i64,
    pub origin: WaitStateOrigin,
    pub store_seq: i64,
    pub recording_seq: i64,
    /// The stored row's version (`SessionWaitStateRecord::version`); 0 for a
    /// row not read from the store.
    pub version: i64,
    /// The status the row was projected with.
    pub status: Option<SessionStatus>,
    /// The projection: what readers show. Only the activity fields the fold
    /// sets are filled (`awaiting_input`, `awaiting_input_source`, `state`,
    /// `state_source`, `state_since`, `state_counts`, `state_unobservable`).
    pub activity: SessionActivity,
    /// The wait the projection holds (`activity.awaiting_input`).
    pub waiting: Option<Waiting>,
}

impl WaitStateRow {
    /// An empty row: the fold of no event, projected with `status`.
    pub fn empty(
        session_id: &str,
        org_id: Option<String>,
        team_id: Option<String>,
        status: Option<SessionStatus>,
        origin: WaitStateOrigin,
    ) -> Self {
        let mut row = Self {
            session_id: session_id.to_string(),
            org_id,
            team_id,
            fold: WaitFold::default(),
            fold_version: WAIT_FOLD_VERSION,
            origin,
            store_seq: 0,
            recording_seq: 0,
            version: 0,
            status,
            activity: SessionActivity::default(),
            waiting: None,
        };
        row.reproject();
        row
    }

    /// Recompute the projection from the fold and the status. The one place
    /// the projection is computed; readers copy it.
    fn reproject(&mut self) {
        let mut activity = SessionActivity::default();
        self.fold.project(&mut activity, self.status.as_ref());
        self.waiting = self.fold.waiting_in(self.status.as_ref()).cloned();
        self.activity = activity;
    }

    /// The row as stored.
    pub fn to_record(&self) -> anyhow::Result<SessionWaitStateRecord> {
        let waiting = self.waiting.as_ref();
        Ok(SessionWaitStateRecord {
            session_id: self.session_id.clone(),
            org_id: self.org_id.clone(),
            team_id: self.team_id.clone(),
            state: self.activity.state.clone(),
            state_source: self.activity.state_source.clone(),
            state_since: self.activity.state_since.and_then(|since| i64::try_from(since).ok()),
            needs_input: self.activity.awaiting_input,
            kind: waiting.map(|waiting| kind_text(waiting.kind)).transpose()?,
            entered_at: waiting
                .map(|waiting| waiting.since.to_rfc3339_opts(SecondsFormat::Millis, true)),
            question: waiting.and_then(|waiting| waiting.question.clone()),
            request_id: waiting.and_then(|waiting| waiting.request_id.clone()),
            budget: waiting.and_then(|waiting| waiting.budget.as_ref()).map(json).transpose()?,
            counts: self.activity.state_counts.as_ref().map(json).transpose()?,
            unobservable: self.activity.state_unobservable.as_ref().map(json).transpose()?,
            sources: None,
            status: self.status.as_ref().map(status_text).transpose()?,
            fold: serde_json::to_string(&self.fold)?,
            fold_version: self.fold_version,
            origin: self.origin,
            store_seq: self.store_seq,
            recording_seq: self.recording_seq,
            route: None,
            alive: None,
            runner_lease_until: None,
            manager_due_at: None,
            version: self.version,
            updated_at: String::new(),
        })
    }

    /// The row a stored record holds, for the next write to build on: its
    /// fold, marks and status, with the projection recomputed from them (the
    /// same projection the record's columns hold, for a record of the
    /// current [`WAIT_FOLD_VERSION`]). Readers copy the record's columns
    /// instead.
    pub fn from_record(record: &SessionWaitStateRecord) -> anyhow::Result<Self> {
        let fold: WaitFold = serde_json::from_str(&record.fold)?;
        let status = record.status.as_deref().and_then(SessionStatus::from_wire_str);
        let mut row = Self {
            session_id: record.session_id.clone(),
            org_id: record.org_id.clone(),
            team_id: record.team_id.clone(),
            fold,
            fold_version: record.fold_version,
            origin: record.origin,
            store_seq: record.store_seq,
            recording_seq: record.recording_seq,
            version: record.version,
            status,
            activity: SessionActivity::default(),
            waiting: None,
        };
        row.reproject();
        Ok(row)
    }

    fn mark(&self, stream: Stream) -> i64 {
        match stream {
            Stream::Store => self.store_seq,
            Stream::Recording => self.recording_seq,
        }
    }

    fn set_mark(&mut self, stream: Stream, pos: i64) {
        match stream {
            Stream::Store => self.store_seq = pos,
            Stream::Recording => self.recording_seq = pos,
        }
    }
}

/// The JSON text of a JSON column.
fn json<T: serde::Serialize>(value: &T) -> anyhow::Result<String> {
    Ok(serde_json::to_string(value)?)
}

/// The snake-case spelling of an inbox item kind (`ah inbox list --kind`).
fn kind_text(kind: ah_inbox::InboxItemKind) -> anyhow::Result<String> {
    match serde_json::to_value(kind)? {
        serde_json::Value::String(text) => Ok(text),
        other => anyhow::bail!("inbox item kind serialized as {other}"),
    }
}

/// The REST contract's spelling of a session status.
fn status_text(status: &SessionStatus) -> anyhow::Result<String> {
    Ok(crate::models::DatabaseSessionStore::session_status_to_string(status.clone()))
}

/// The next row after `event`, at position `pos` of `stream`, reached the
/// server, for a session in `status` (`None`: the status the row has).
/// `None` when the row does not change:
///
/// * the seq guard: `pos` is at or below the stream's mark, so the event (or
///   a later one) was already applied;
/// * the event cannot change the fold ([`WaitFold::is_relevant`]).
///
/// With no row, the fold starts empty and the row is `partial`: the events
/// before this one were never applied, and the backfill rebuilds it.
pub fn advance(
    row: Option<WaitStateRow>,
    session_id: &str,
    stream: Stream,
    pos: i64,
    event: &SessionEvent,
    status: Option<&SessionStatus>,
) -> Option<WaitStateRow> {
    if !WaitFold::is_relevant(event) {
        return None;
    }
    let mut row = match row {
        Some(row) if pos <= row.mark(stream) => return None,
        // A tool call or user input releases only the wait of a recorder
        // that never published a state, and once one did it never changes
        // the fold again: skipping it saves a row write per tool call.
        Some(row) if !row.fold.input_releases() && WaitFold::releases_on_input_only(event) => {
            return None;
        }
        Some(row) => row,
        None => WaitStateRow::empty(session_id, None, None, None, WaitStateOrigin::Partial),
    };
    row.fold.apply(event);
    row.set_mark(stream, pos);
    if let Some(status) = status {
        row.status = Some(status.clone());
    }
    // The fold keeps the version of the rules that built it: one event
    // applied by the current rules does not make an older fold current, and
    // the backfill must still refold it (review finding M7 of milestone M16).
    row.reproject();
    Some(row)
}

/// The row re-projected for a session now in `status`; `None` when the
/// status is the one the row has.
pub fn set_status(mut row: WaitStateRow, status: SessionStatus) -> Option<WaitStateRow> {
    if row.status.as_ref() == Some(&status) {
        return None;
    }
    row.status = Some(status);
    row.reproject();
    Some(row)
}

/// What the `sessions` table says of a session: its organization, team and
/// status. `None` for a session without a store row (recording-only).
struct SessionMeta {
    org_id: Option<String>,
    team_id: Option<String>,
    status: Option<SessionStatus>,
}

async fn session_meta(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
) -> anyhow::Result<Option<SessionMeta>> {
    let sql = ah_local_db::dialect::portable_conn(
        conn,
        "SELECT CAST(org_id AS TEXT) AS org_id, team_id, status FROM sessions WHERE id = ?",
    );
    let Some(row) = sqlx::query(&sql).bind(session_id).fetch_optional(&mut *conn).await? else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    Ok(Some(SessionMeta {
        org_id: row.try_get("org_id")?,
        team_id: row.try_get("team_id")?,
        status: SessionStatus::from_wire_str(&status),
    }))
}

/// The stored row of `session_id` in the caller's transaction. A row whose
/// fold does not decode (written by a build with another fold shape) is
/// treated as absent, so the next write starts a `partial` row the backfill
/// rebuilds.
async fn read_row(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
) -> anyhow::Result<Option<WaitStateRow>> {
    let Some(record) = SessionWaitStateStore::get_in_tx(conn, session_id).await? else {
        return Ok(None);
    };
    match WaitStateRow::from_record(&record) {
        Ok(row) => Ok(Some(row)),
        Err(error) => {
            tracing::warn!(
                session_id,
                fold_version = record.fold_version,
                "a stored wait-state fold does not decode; the row is rebuilt: {error:#}"
            );
            Ok(None)
        }
    }
}

/// Apply `events` (each at its position of `stream`) to `session_id`'s row
/// on `conn`, whose transaction the caller commits. `status_hint` is the
/// status to project with when the session has no store row.
async fn apply_in_tx(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    stream: Stream,
    events: &[(i64, &SessionEvent)],
    status_hint: Option<&SessionStatus>,
) -> anyhow::Result<bool> {
    if !events.iter().any(|(_, event)| WaitFold::is_relevant(event)) {
        return Ok(false);
    }
    let meta = session_meta(conn, session_id).await?;
    let status = meta.as_ref().map_or(status_hint.cloned(), |meta| meta.status.clone());
    let mut row = read_row(conn, session_id).await?;
    let mut changed = false;
    for (pos, event) in events {
        if let Some(next) = advance(
            row.clone(),
            session_id,
            stream,
            *pos,
            event,
            status.as_ref(),
        ) {
            row = Some(next);
            changed = true;
        }
    }
    let Some(mut row) = row.filter(|_| changed) else {
        return Ok(false);
    };
    if let Some(meta) = meta {
        row.org_id = meta.org_id.or(row.org_id);
        row.team_id = meta.team_id.or(row.team_id);
    }
    SessionWaitStateStore::upsert_in_tx(conn, &row.to_record()?).await?;
    Ok(true)
}

/// The [`SessionEventHook`] that advances a session's row inside the
/// transaction of each of its `session_events` appends (stream
/// [`Stream::Store`], position the assigned `seq`). Its error fails the
/// append.
#[derive(Debug, Default)]
pub struct WaitStateHook;

impl WaitStateHook {
    /// The hook, shared.
    pub fn shared() -> SharedSessionEventHook {
        Arc::new(Self)
    }
}

#[async_trait::async_trait]
impl SessionEventHook for WaitStateHook {
    async fn after_append(
        &self,
        conn: &mut sqlx::AnyConnection,
        appended: AppendedSessionEvent<'_>,
    ) -> ah_local_db::Result<()> {
        // The payload is the REST event's canonical durable form
        // (`ah_rest_api_contract::durable_session_event`), decoded as
        // `DatabaseSessionStore::load_session_events_from_sqlite` decodes
        // it. One that does not decode is not an event the fold knows.
        let Some(event) = appended
            .payload
            .and_then(|payload| serde_json::from_str::<SessionEvent>(payload).ok())
        else {
            return Ok(());
        };
        apply_in_tx(
            conn,
            appended.session_id,
            Stream::Store,
            &[(appended.seq, &event)],
            None,
        )
        .await
        .map(|_| ())
        .map_err(|error| ah_local_db::Error::generic(format!("session wait state: {error:#}")))
    }
}

/// What one fold of a session's recording by the recording-summary
/// maintainer brings to the session's row ([`advance_recording_in_tx`]).
#[derive(Debug, Clone, Default)]
pub struct RecordingBlocks {
    /// The row's version when the maintainer read it, before it read the
    /// recording; `None`: there was no row.
    pub base_version: Option<i64>,
    /// The fold read the recording from its first block: every event of it
    /// is among [`Self::events`] or at or below the row's mark.
    pub from_start: bool,
    /// The recording turned out to be another file than the one the summary
    /// followed (a re-import, a recorder that created it again): its events
    /// are numbered from its start, so the row is built from them alone.
    pub restarted: bool,
    /// The wait-relevant events after the row's recording mark, each at its
    /// position ([`Stream::Recording`]).
    pub events: Vec<(i64, SessionEvent)>,
}

/// Advance `session_id`'s row with the blocks one fold of its recording
/// read, inside the maintainer's transaction (begun with
/// `SessionWaitStateStore::begin_write`), which also writes the recording's
/// summary. `status_hint` is the recording's own status, projected with when
/// the session has no store row.
///
/// On a server that keeps a recording for its sessions, the recording is
/// each session's one ordered event stream (the store mirrors every event it
/// appends into it), and this is the only writer of the row's recording
/// stream; the store's hook is off there. A row is built from the recording
/// alone, and complete (`origin = backfill`), when the fold read the whole
/// file and the session had no row, or the file was replaced.
///
/// Returns `false`, writing nothing, when the row is no longer the one the
/// maintainer read (its version moved: a status change, a reset, a deletion
/// since); the caller rolls back and folds again.
pub async fn advance_recording_in_tx(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    blocks: &RecordingBlocks,
    status_hint: Option<&SessionStatus>,
) -> anyhow::Result<bool> {
    let rebuild = blocks.restarted || (blocks.from_start && blocks.base_version.is_none());
    if !rebuild && blocks.events.is_empty() {
        return Ok(true);
    }
    let current = SessionWaitStateStore::get_in_tx(conn, session_id).await?;
    if current.as_ref().map(|row| row.version) != blocks.base_version {
        return Ok(false);
    }
    let meta = session_meta(conn, session_id).await?;
    let status = meta.as_ref().map_or(status_hint.cloned(), |meta| meta.status.clone());
    let mut row = if rebuild {
        let mut row = WaitStateRow::empty(session_id, None, None, None, WaitStateOrigin::Backfill);
        row.version = current.as_ref().map_or(0, |row| row.version);
        Some(row)
    } else {
        match current.as_ref().map(WaitStateRow::from_record).transpose() {
            Ok(row) => row,
            // A fold this build cannot read: start a `partial` row, which the
            // backfill rebuilds.
            Err(error) => {
                tracing::warn!(
                    session_id,
                    "a stored wait-state fold does not decode: {error:#}"
                );
                None
            }
        }
    };
    let mut changed = rebuild;
    for (pos, event) in &blocks.events {
        if let Some(next) = advance(
            row.clone(),
            session_id,
            Stream::Recording,
            *pos,
            event,
            status.as_ref(),
        ) {
            row = Some(next);
            changed = true;
        }
    }
    let Some(mut row) = row.filter(|_| changed) else {
        return Ok(true);
    };
    if row.status != status {
        row.status = status;
        row.reproject();
    }
    if let Some(meta) = meta {
        row.org_id = meta.org_id.or(row.org_id);
        row.team_id = meta.team_id.or(row.team_id);
    }
    SessionWaitStateStore::upsert_in_tx(conn, &row.to_record()?).await?;
    Ok(true)
}

/// Re-project `session_id`'s row, if it has one, for `status`, inside the
/// caller's transaction.
pub async fn set_status_in_tx(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    status: SessionStatus,
) -> anyhow::Result<()> {
    let Some(row) = read_row(conn, session_id).await? else {
        return Ok(());
    };
    if let Some(row) = set_status(row, status) {
        SessionWaitStateStore::upsert_in_tx(conn, &row.to_record()?).await?;
    }
    Ok(())
}

/// [`set_status_in_tx`] in a transaction of its own, for a status change the
/// store made outside one.
pub async fn set_status_now(
    pool: &sqlx::AnyPool,
    session_id: &str,
    status: SessionStatus,
) -> anyhow::Result<()> {
    let mut tx = SessionWaitStateStore::begin_write(pool).await?;
    set_status_in_tx(&mut tx, session_id, status).await?;
    tx.commit().await?;
    Ok(())
}

/// Bring every row whose status is not its `sessions` row's up to that
/// status, through [`set_status_now`] (the one projection), and return how
/// many changed. `session_ids` narrows it; `None` checks every row.
///
/// The server's own status writes re-project the row as they write the
/// status, but other writers of `sessions.status` do not: the daemon's
/// recorder (`publish_terminal_status`), its start-up interruption of the
/// sessions it no longer runs, the rate-limit wake and the delivery
/// journal's resumes, in four crates (review finding H3 of milestone M16).
/// Readers call this before they copy rows, so a row is never read with a
/// status the `sessions` table no longer holds; they still never project.
pub async fn catch_up_statuses(
    pool: &sqlx::AnyPool,
    session_ids: Option<&[String]>,
) -> anyhow::Result<usize> {
    let mut changed = 0;
    for drift in SessionWaitStateStore::status_drift(pool, session_ids).await? {
        let Some(status) = SessionStatus::from_wire_str(&drift.session_status) else {
            continue;
        };
        let projected = drift.row_status.as_deref().and_then(SessionStatus::from_wire_str);
        if projected.as_ref() == Some(&status) {
            continue;
        }
        set_status_now(pool, &drift.session_id, status).await?;
        changed += 1;
    }
    Ok(changed)
}

/// Give a new session its empty, complete row (`origin = live`), unless it
/// has one already (an event raced the creation) or already has a history
/// (an id inserted again, a recording registered as a session): an empty row
/// would then claim to be complete without having applied that history, so
/// none is made and the backfill builds the row. A session that starts with
/// its row never needs the backfill.
pub async fn create_live_in_tx(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    org_id: Option<String>,
    team_id: Option<String>,
    status: Option<SessionStatus>,
) -> anyhow::Result<()> {
    if SessionWaitStateStore::get_in_tx(conn, session_id).await?.is_some() {
        return Ok(());
    }
    let history_sql = ah_local_db::dialect::portable_conn(
        conn,
        "SELECT (SELECT COUNT(*) FROM session_events WHERE session_id = ?) \
              + (SELECT COUNT(*) FROM recordings_index \
                 WHERE session_id = ? AND acknowledged_seq > 0) AS history",
    );
    let history: i64 = sqlx::query(&history_sql)
        .bind(session_id)
        .bind(session_id)
        .fetch_one(&mut *conn)
        .await?
        .try_get("history")?;
    if history > 0 {
        return Ok(());
    }
    let row = WaitStateRow::empty(session_id, org_id, team_id, status, WaitStateOrigin::Live);
    SessionWaitStateStore::upsert_in_tx(conn, &row.to_record()?).await?;
    Ok(())
}

/// [`create_live_in_tx`] in a transaction of its own.
pub async fn create_live(
    pool: &sqlx::AnyPool,
    session_id: &str,
    org_id: Option<String>,
    team_id: Option<String>,
    status: Option<SessionStatus>,
) -> anyhow::Result<()> {
    let mut tx = SessionWaitStateStore::begin_write(pool).await?;
    create_live_in_tx(&mut tx, session_id, org_id, team_id, status).await?;
    tx.commit().await?;
    Ok(())
}

/// Forget `session_id`'s row inside the caller's transaction, for a
/// re-import that empties its recording: the recording is the session's one
/// event stream on a server that imports, and the new one is numbered from
/// its start again, so the recording-summary maintainer builds the row from
/// it as it folds it from its first block ([`advance_recording_in_tx`]). A
/// fold of the old recording that read the row before this cannot write it
/// back: the row it read is gone, so its compare-and-set fails (review
/// finding H6 of milestone M16).
pub async fn reset_recording_in_tx(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
) -> anyhow::Result<()> {
    SessionWaitStateStore::delete_in_tx(conn, session_id).await?;
    Ok(())
}

/// Remove `session_id`'s row (the session was deleted).
pub async fn delete(pool: &sqlx::AnyPool, session_id: &str) -> anyhow::Result<()> {
    SessionWaitStateStore::delete(pool, session_id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    //! The fold at ingest, over real events and, for the writes, a real
    //! SQLite database migrated from genesis. Nothing is mocked.

    use ah_rest_api_contract::{SessionAgentQuestionKind, SessionDeliverer};

    use super::*;

    const T0: u64 = 1_800_000_000_000;

    fn at(offset_secs: u64) -> u64 {
        T0 + offset_secs * 1000
    }

    fn question(offset: u64) -> SessionEvent {
        SessionEvent::agent_question(
            "q-1",
            SessionAgentQuestionKind::FreeForm,
            "Which branch?",
            &[],
            at(offset),
        )
    }

    fn resumed(offset: u64) -> SessionEvent {
        SessionEvent::session_resumed(SessionDeliverer::Human, at(offset))
    }

    fn parked(offset: u64) -> SessionEvent {
        SessionEvent::session_awaiting_input("claude-stop-hook", at(offset))
    }

    /// Fold `events` in order through [`advance`] from no row, each at its
    /// position of `stream`, keeping the last row.
    fn fold(stream: Stream, events: &[(i64, SessionEvent)]) -> WaitStateRow {
        let mut row = None;
        for (pos, event) in events {
            if let Some(next) = advance(row.clone(), "s", stream, *pos, event, None) {
                row = Some(next);
            }
        }
        row.expect("a relevant event made a row")
    }

    #[test]
    fn a_park_projects_the_wait_into_the_row_columns() {
        let row = fold(Stream::Store, &[(1, question(10))]);
        assert_eq!(row.origin, WaitStateOrigin::Partial, "no base row: partial");
        assert_eq!(row.store_seq, 1);
        let record = row.to_record().expect("record");
        assert!(record.needs_input);
        assert_eq!(record.kind.as_deref(), Some("blocked_question"));
        assert_eq!(record.question.as_deref(), Some("Which branch?"));
        assert_eq!(record.state.as_deref(), Some("waiting_on_operator"));
        let since = chrono::DateTime::from_timestamp_millis(i64::try_from(at(10)).unwrap())
            .unwrap()
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        assert_eq!(record.entered_at.as_deref(), Some(since.as_str()));
        assert_eq!(record.fold_version, WAIT_FOLD_VERSION);
        // The record reads back as the same row.
        assert_eq!(WaitStateRow::from_record(&record).expect("row"), row);
    }

    /// The seq guard (M16): a replayed recording upload, an out-of-order
    /// recording frame and a re-delivered store event are all ignored, so
    /// none moves the row backwards; and each stream has its own mark.
    #[test]
    fn test_wait_state_seq_guard_ignores_replayed_and_out_of_order_events() {
        let unchanged = |row: &WaitStateRow, stream, pos, event: &SessionEvent| {
            advance(Some(row.clone()), "s", stream, pos, event, None).is_none()
        };

        // Replayed: frames 1..=3 (a park, a resume, a question), then the
        // whole batch uploaded again. Without the guard the replayed resume
        // would release the question.
        let batch = [(1, parked(1)), (2, resumed(2)), (3, question(3))];
        let row = fold(Stream::Recording, &batch);
        assert!(row.activity.awaiting_input);
        assert_eq!(row.recording_seq, 3);
        for (pos, event) in &batch {
            assert!(
                unchanged(&row, Stream::Recording, *pos, event),
                "replayed frame {pos} was applied again"
            );
        }

        // Out of order: frame 3 (a question) arrives before frame 2 (the
        // resume that preceded it); the late frame is refused.
        let row = fold(Stream::Recording, &[(1, parked(1)), (3, question(3))]);
        assert!(
            unchanged(&row, Stream::Recording, 2, &resumed(2)),
            "a frame below the mark is refused"
        );
        assert!(
            row.activity.awaiting_input,
            "the later question still holds"
        );

        // Re-delivered store event: the question at its own seq again, after
        // the resume released it.
        let row = fold(Stream::Store, &[(4, question(4)), (5, resumed(5))]);
        assert!(!row.activity.awaiting_input);
        assert!(unchanged(&row, Stream::Store, 4, &question(4)));
        assert!(unchanged(&row, Stream::Store, 5, &resumed(5)));

        // The streams are numbered independently: recording frame 1 is new.
        let recorded = advance(Some(row), "s", Stream::Recording, 1, &parked(6), None)
            .expect("the recording stream has its own mark");
        assert_eq!((recorded.store_seq, recorded.recording_seq), (5, 1));
        assert!(recorded.activity.awaiting_input);
    }

    #[test]
    fn an_irrelevant_event_leaves_the_row_alone() {
        let row = fold(Stream::Store, &[(1, question(1))]);
        let log = SessionEvent::status(SessionStatus::Running, at(2));
        assert!(!WaitFold::is_relevant(&log));
        assert!(advance(Some(row), "s", Stream::Store, 2, &log, None).is_none());
    }

    #[test]
    fn set_status_re_projects_with_the_new_status() {
        let row = fold(Stream::Store, &[(1, parked(1))]);
        assert!(row.activity.awaiting_input);
        let cancelled = set_status(row.clone(), SessionStatus::Cancelled).expect("changed");
        assert!(
            !cancelled.activity.awaiting_input,
            "a cancel ends a turn-end wait"
        );
        assert_eq!(
            cancelled.to_record().unwrap().status.as_deref(),
            Some("cancelled")
        );
        assert!(
            set_status(cancelled, SessionStatus::Cancelled).is_none(),
            "unchanged"
        );
    }

    async fn database() -> ah_local_db::Database {
        ah_local_db::Database::open_in_memory().await.expect("database")
    }

    /// The maintainer's write ([`advance_recording_in_tx`]): a fold of the
    /// whole file builds a complete row; a fold of the same records again is
    /// refused by the guard; a row written since the maintainer read it is
    /// not written over; an older fold keeps its version (M7); and a tool
    /// call after a published state writes nothing.
    #[tokio::test]
    async fn the_recording_maintainer_builds_and_advances_the_row_in_its_transaction() {
        let db = database().await;
        let write = |blocks: RecordingBlocks| {
            let pool = db.pool().clone();
            async move {
                let mut tx = SessionWaitStateStore::begin_write(&pool).await.unwrap();
                let written = advance_recording_in_tx(&mut tx, "s", &blocks, None).await.unwrap();
                tx.commit().await.unwrap();
                written
            }
        };
        let get = || async { SessionWaitStateStore::get(db.pool(), "s").await.unwrap() };

        // The whole file, no row yet: complete.
        let batch = vec![(1, parked(1)), (2, resumed(2)), (3, question(3))];
        assert!(
            write(RecordingBlocks {
                base_version: None,
                from_start: true,
                restarted: false,
                events: batch.clone(),
            })
            .await
        );
        let row = get().await.expect("row");
        assert_eq!(
            row.origin,
            WaitStateOrigin::Backfill,
            "a fold of the whole file"
        );
        assert_eq!((row.recording_seq, row.needs_input), (3, true));

        // The same records again (a fold made again from the start): refused
        // by the guard, the row unchanged.
        assert!(
            write(RecordingBlocks {
                base_version: Some(row.version),
                from_start: false,
                restarted: false,
                events: batch,
            })
            .await
        );
        assert_eq!(
            get().await.expect("row").version,
            row.version,
            "nothing written"
        );

        // A fold that read an older version: refused, and told to fold again.
        assert!(
            !write(RecordingBlocks {
                base_version: Some(row.version - 1),
                from_start: false,
                restarted: false,
                events: vec![(4, resumed(4))],
            })
            .await
        );
        assert!(get().await.expect("row").needs_input);

        // M7: a row of an older fold version keeps it when an event is applied.
        let mut old = get().await.expect("row");
        old.fold_version = WAIT_FOLD_VERSION - 1;
        let mut tx = SessionWaitStateStore::begin_write(db.pool()).await.unwrap();
        SessionWaitStateStore::upsert_in_tx(&mut tx, &old).await.unwrap();
        tx.commit().await.unwrap();
        let old = get().await.expect("row");
        assert!(
            write(RecordingBlocks {
                base_version: Some(old.version),
                from_start: false,
                restarted: false,
                events: vec![(4, resumed(4))],
            })
            .await
        );
        let row = get().await.expect("row");
        assert!(!row.needs_input);
        assert_eq!(
            row.fold_version,
            WAIT_FOLD_VERSION - 1,
            "still refolded by the backfill"
        );

        // Once a state was published, a tool call changes nothing and is not
        // written.
        let published = SessionEvent::session_activity_observation(
            ah_agent_activity::STATE_EVENT,
            serde_json::json!({"state": "working"}).to_string(),
            at(5),
        );
        assert!(
            write(RecordingBlocks {
                base_version: Some(row.version),
                from_start: false,
                restarted: false,
                events: vec![(5, published)],
            })
            .await
        );
        let row = get().await.expect("row");
        let tool = SessionEvent::tool_use(
            "Bash".to_string(),
            "{}".to_string(),
            "t-1".to_string(),
            ah_rest_api_contract::SessionToolStatus::Started,
            at(6),
        );
        let base = WaitStateRow::from_record(&row).unwrap();
        assert!(advance(Some(base), "s", Stream::Recording, 6, &tool, None).is_none());
    }

    #[tokio::test]
    async fn create_live_makes_a_complete_row_only_for_a_session_without_history() {
        let db = database().await;
        create_live(db.pool(), "fresh", None, None, Some(SessionStatus::Running))
            .await
            .unwrap();
        let row = SessionWaitStateStore::get(db.pool(), "fresh").await.unwrap().expect("row");
        assert_eq!(row.origin, WaitStateOrigin::Live);
        assert!(!row.needs_input);

        ah_local_db::SessionEventStore::new(db.pool())
            .append("old", "log", None)
            .await
            .expect("append");
        create_live(db.pool(), "old", None, None, Some(SessionStatus::Running))
            .await
            .unwrap();
        assert!(
            SessionWaitStateStore::get(db.pool(), "old").await.unwrap().is_none(),
            "a session with a history is left to the backfill"
        );
    }

    /// H6: a re-import forgets the row in its own transaction, and a fold of
    /// the old recording that read the row before cannot write it back.
    #[tokio::test]
    async fn a_reimport_forgets_the_row_and_fences_a_fold_of_the_old_recording() {
        let db = database().await;
        let mut tx = SessionWaitStateStore::begin_write(db.pool()).await.unwrap();
        let blocks = RecordingBlocks {
            base_version: None,
            from_start: true,
            restarted: false,
            events: vec![(1, question(1))],
        };
        assert!(advance_recording_in_tx(&mut tx, "s", &blocks, None).await.unwrap());
        tx.commit().await.unwrap();
        let read = SessionWaitStateStore::get(db.pool(), "s").await.unwrap().expect("row");

        let mut tx = SessionWaitStateStore::begin_write(db.pool()).await.unwrap();
        reset_recording_in_tx(&mut tx, "s").await.unwrap();
        tx.commit().await.unwrap();
        assert!(SessionWaitStateStore::get(db.pool(), "s").await.unwrap().is_none());

        // The old recording's fold, which read the row before the reset.
        let mut tx = SessionWaitStateStore::begin_write(db.pool()).await.unwrap();
        let stale = RecordingBlocks {
            base_version: Some(read.version),
            from_start: false,
            restarted: false,
            events: vec![(2, resumed(2))],
        };
        assert!(!advance_recording_in_tx(&mut tx, "s", &stale, None).await.unwrap());
        tx.rollback().await.unwrap();
        assert!(SessionWaitStateStore::get(db.pool(), "s").await.unwrap().is_none());
    }
}
