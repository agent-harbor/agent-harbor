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
pub const WAIT_FOLD_VERSION: i64 = 2;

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
            wait_source: self.activity.awaiting_input_source.clone(),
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
    // Every session of the store stream has a `sessions` row: one without
    // was deleted (its row with it), and an event that raced the deletion
    // must not start a `partial` row for it again.
    let Some(meta) = meta else {
        return Ok(false);
    };
    let status = meta.status.clone().or_else(|| status_hint.cloned());
    let meta = Some(meta);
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
    /// position ([`Stream::Recording`]). A delivery's events are not among
    /// them ([`Self::untrusted`]).
    pub events: Vec<(i64, SessionEvent)>,
    /// The blocks hold a wait-relevant event of a delivery. The delivery
    /// journal commits a delivery in SQL first and projects its events into
    /// the recording afterwards, possibly much later (a recovery after a
    /// restart), so their place in the file is not their place in the
    /// session's order (review of milestone M16, finding 1). They are not
    /// applied here: the row is marked `partial`, and the maintainer
    /// rebuilds it from the session's merged history ([`rebuild_row`]) once
    /// the fold is written, leaving it to the backfill if that fails.
    pub untrusted: bool,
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
    Ok(
        advance_recording_reporting_in_tx(conn, session_id, blocks, status_hint)
            .await?
            .is_some(),
    )
}

/// [`advance_recording_in_tx`], saying also whether the write changed what
/// the session waits on ([`wait_changed`]): `None` when the row was not the
/// one the maintainer read, else `Some(changed)`. The maintainer wakes the
/// inbox's readers (the cache-expiry notifier, the evaluation scheduler) on
/// such a change once its transaction commits.
pub async fn advance_recording_reporting_in_tx(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
    blocks: &RecordingBlocks,
    status_hint: Option<&SessionStatus>,
) -> anyhow::Result<Option<bool>> {
    let rebuild = blocks.restarted || (blocks.from_start && blocks.base_version.is_none());
    if !rebuild && blocks.events.is_empty() && !blocks.untrusted {
        return Ok(Some(false));
    }
    let current = SessionWaitStateStore::get_in_tx(conn, session_id).await?;
    if current.as_ref().map(|row| row.version) != blocks.base_version {
        return Ok(None);
    }
    let meta = session_meta(conn, session_id).await?;
    let status = meta.as_ref().map_or(status_hint.cloned(), |meta| meta.status.clone());
    let mut row = if rebuild {
        // The whole file is the whole history only when the session has no
        // event outside it: a session whose `session_events` predate the
        // recording (a recordings directory configured later, a mirror that
        // failed, a re-import) is built from the file but left `partial`, so
        // the backfill rebuilds it from the merged history (review of
        // milestone M16, finding 6).
        let origin = if store_history_exists(conn, session_id).await? {
            WaitStateOrigin::Partial
        } else {
            WaitStateOrigin::Backfill
        };
        let mut row = WaitStateRow::empty(session_id, None, None, None, origin);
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
    if blocks.untrusted {
        if let Some(row) = row.as_mut().filter(|row| row.origin != WaitStateOrigin::Partial) {
            row.origin = WaitStateOrigin::Partial;
            changed = true;
        }
    }
    let Some(mut row) = row.filter(|_| changed) else {
        return Ok(Some(false));
    };
    if row.status != status {
        row.status = status;
        row.reproject();
    }
    if let Some(meta) = meta {
        row.org_id = meta.org_id.or(row.org_id);
        row.team_id = meta.team_id.or(row.team_id);
    }
    let record = row.to_record()?;
    // A row left for the backfill to rebuild wakes it too.
    let wait_changed =
        wait_changed(current.as_ref(), Some(&record)) || record.origin == WaitStateOrigin::Partial;
    SessionWaitStateStore::upsert_in_tx(conn, &record).await?;
    Ok(Some(wait_changed))
}

/// Whether going from `before` to `after` changes what the session waits on
/// as the inbox lists it: whether it needs input, the item's kind, or the
/// start of its wait (and so the item's id).
pub fn wait_changed(
    before: Option<&SessionWaitStateRecord>,
    after: Option<&SessionWaitStateRecord>,
) -> bool {
    let key = |record: Option<&SessionWaitStateRecord>| {
        record
            .filter(|record| record.needs_input)
            .map(|record| (record.kind.clone(), record.entered_at.clone()))
    };
    key(before) != key(after)
}

/// Whether `session_id` has events in `session_events`.
async fn store_history_exists(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
) -> anyhow::Result<bool> {
    let sql = ah_local_db::dialect::portable_conn(
        conn,
        "SELECT COUNT(*) AS events FROM session_events WHERE session_id = ?",
    );
    let events: i64 = sqlx::query(&sql)
        .bind(session_id)
        .fetch_one(&mut *conn)
        .await?
        .try_get("events")?;
    Ok(events > 0)
}

/// The [`SessionEventHook`] of the delivery journal on a server whose rows
/// are advanced from the recording: it marks the session's row `partial`
/// inside the transaction that commits a wait-relevant delivery event. The
/// journal reaches the recording only when it projects the delivery,
/// after this commit and possibly much later, so the recording's order
/// cannot be trusted for the session until the backfill has rebuilt the row
/// from the merged history (review of milestone M16, finding 1).
#[derive(Debug, Default)]
pub struct UntrustedStreamHook;

impl UntrustedStreamHook {
    /// The hook, shared.
    pub fn shared() -> SharedSessionEventHook {
        Arc::new(Self)
    }
}

#[async_trait::async_trait]
impl SessionEventHook for UntrustedStreamHook {
    async fn after_append(
        &self,
        conn: &mut sqlx::AnyConnection,
        appended: AppendedSessionEvent<'_>,
    ) -> ah_local_db::Result<()> {
        let relevant = appended
            .payload
            .and_then(|payload| serde_json::from_str::<SessionEvent>(payload).ok())
            .is_some_and(|event| WaitFold::is_relevant(&event));
        if relevant {
            SessionWaitStateStore::mark_partial_in_tx(conn, appended.session_id).await?;
        }
        Ok(())
    }
}

/// Mark `session_id`'s row `partial`, if it has one and `event` can change
/// it: the event was stored but its stream will not carry it in order (its
/// mirror into the recording failed; review of milestone M16, finding 2).
/// The backfill rebuilds the row from the merged history. A failure is
/// logged.
pub async fn mark_untrusted(pool: &sqlx::AnyPool, session_id: &str, event: &SessionEvent) {
    if !WaitFold::is_relevant(event) {
        return;
    }
    if let Err(error) = SessionWaitStateStore::mark_partial(pool, session_id).await {
        tracing::warn!(
            session_id,
            "marking a wait-state row for rebuilding failed: {error:#}"
        );
    }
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
    // HHP-M6: the row written is installed in the startup facts once this
    // commits.
    installing(async {
        let mut tx = SessionWaitStateStore::begin_write(pool).await?;
        set_status_in_tx(&mut tx, session_id, status).await?;
        tx.commit().await?;
        Ok::<(), anyhow::Error>(())
    })
    .await
}

/// Bring every row whose status is not its `sessions` row's up to that
/// status (the one projection, [`set_status`]), and return how many changed.
/// `session_ids` narrows it; `None` checks every row.
///
/// The server's own status writes re-project the row as they write the
/// status, but other writers of `sessions.status` do not: the daemon's
/// recorder (`publish_terminal_status`), its start-up interruption of the
/// sessions it no longer runs, the rate-limit wake and the delivery
/// journal's resumes, in four crates (review finding H3 of milestone M16).
/// Every reader of the rows calls this before it copies them (the inbox, the
/// session list, the session detail; only on a server that keeps rows,
/// [`rows_kept`]), so a row is not read with a status the `sessions` table
/// held before the read began; they still never project.
pub async fn catch_up_statuses(
    pool: &sqlx::AnyPool,
    session_ids: Option<&[String]>,
) -> anyhow::Result<usize> {
    let drift = SessionWaitStateStore::status_drift(pool, session_ids).await?;
    let ids = drift.into_iter().map(|drift| drift.session_id).collect::<Vec<_>>();
    catch_up_drift(pool, &ids).await
}

/// The waits of the rows whose status the `sessions` table has since
/// changed, re-projected in memory with the status that table holds now,
/// for the inbox to read in place of the stored ones: `None` for a drifted
/// row that waits on nothing under its new status. The caller catches the
/// rows themselves up once it has answered ([`catch_up_in_background`]), so
/// the writes do not compete with the read.
///
/// The inbox answers without waiting for a write (third review of
/// milestone M16, gap 3): a restart that interrupted thousands of sessions
/// outside the store drifts thousands of rows, and catching them up first
/// took seconds. The answer is the one the write will store, since the
/// projection is the write's ([`set_status`]); a status written after the
/// drift query is the next read's. The session list and the detail still
/// catch up the rows they read first.
pub async fn drifted_waits(
    pool: &sqlx::AnyPool,
) -> anyhow::Result<std::collections::HashMap<String, Option<Waiting>>> {
    drifted_waits_of(pool, None).await
}

/// [`drifted_waits`] for the rows of `session_ids` only (every row with
/// `None`): the inbox over the roster of active sessions reads the drift of
/// the waiting rows whose sessions the roster does not hold, by id, instead
/// of joining every row with its session (HHP-M3, L6).
pub async fn drifted_waits_of(
    pool: &sqlx::AnyPool,
    session_ids: Option<&[String]>,
) -> anyhow::Result<std::collections::HashMap<String, Option<Waiting>>> {
    let drift = SessionWaitStateStore::status_drift(pool, session_ids).await?;
    if drift.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let statuses = drift
        .iter()
        .map(|drift| (drift.session_id.as_str(), drift.session_status.as_str()))
        .collect::<std::collections::HashMap<_, _>>();
    let ids = drift.iter().map(|drift| drift.session_id.clone()).collect::<Vec<_>>();
    let mut waits = std::collections::HashMap::with_capacity(ids.len());
    for record in SessionWaitStateStore::get_many(pool, &ids).await? {
        let status = statuses
            .get(record.session_id.as_str())
            .and_then(|status| SessionStatus::from_wire_str(status));
        let waiting = match (WaitStateRow::from_record(&record), status) {
            (Ok(row), Some(status)) => match set_status(row, status) {
                Some(row) => row.waiting,
                None => waiting_of(&record),
            },
            // A fold this build cannot read, or a status it does not know:
            // the row as it is stored, until a write decides.
            _ => waiting_of(&record),
        };
        waits.insert(record.session_id, waiting);
    }
    Ok(waits)
}

/// Catch the rows of `session_ids` up with their sessions' statuses
/// ([`catch_up_statuses`]) in a background task: the writes
/// [`drifted_waits`] leaves for after the inbox's answer.
pub fn catch_up_in_background(pool: &sqlx::AnyPool, session_ids: Vec<String>) {
    if session_ids.is_empty() {
        return;
    }
    // One background catch-up at a time: a read while one runs projects the
    // rows it has not reached yet again. The flag is cleared however the task
    // ends (a panic, or a runtime that drops it).
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    if !RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let running = Running;
        let pool = pool.clone();
        tokio::spawn(async move {
            let _running = running;
            if let Err(error) = catch_up_statuses(&pool, Some(&session_ids)).await {
                tracing::warn!(
                    "catching the wait states up with the session statuses failed: {error:#}"
                );
            }
        });
    }
}

/// How many drifted rows [`catch_up_drift`] re-projects in one transaction:
/// a restart that drifted thousands of sessions (the daemon's start-up
/// interruption) is caught up in a few commits instead of one each, so the
/// first read after it stays within the inbox's bound (third review of
/// milestone M16, gap 3), while one transaction still holds the write lock
/// for a bounded time.
const CATCH_UP_BATCH: usize = 256;

/// [`catch_up_statuses`] for the drifted rows of `session_ids`. Each is re-projected
/// with the status its session has when the row is written, read in the
/// writing transaction, not the one the drift query saw: a status written
/// between the two is never overwritten with the older one (review of
/// milestone M16, finding 3). The rows are written [`CATCH_UP_BATCH`] to a
/// transaction, in session id order, so two batches take PostgreSQL's
/// per-session locks in the same order.
async fn catch_up_drift(pool: &sqlx::AnyPool, session_ids: &[String]) -> anyhow::Result<usize> {
    let mut ids: Vec<&str> = session_ids.iter().map(String::as_str).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut changed = 0;
    let mut failed = None;
    for batch in ids.chunks(CATCH_UP_BATCH) {
        // A batch that fails is rolled back alone (its transaction is
        // dropped), and the later batches are still caught up.
        let written = async {
            let mut tx = SessionWaitStateStore::begin_write(pool).await?;
            let mut written = 0;
            for session_id in batch {
                if catch_up_status_in_tx(&mut tx, session_id).await? {
                    written += 1;
                }
            }
            tx.commit().await?;
            anyhow::Ok(written)
        }
        .await;
        match written {
            Ok(written) => changed += written,
            Err(error) => failed = Some(error),
        }
    }
    match failed {
        Some(error) => Err(error),
        None => Ok(changed),
    }
}

/// Re-project `session_id`'s row, if it has one, with the status its
/// `sessions` row holds now, read in the transaction that writes the row
/// (which holds the write lock on SQLite and the session's advisory lock on
/// PostgreSQL). Returns whether the row changed.
pub async fn catch_up_status(pool: &sqlx::AnyPool, session_id: &str) -> anyhow::Result<bool> {
    let mut tx = SessionWaitStateStore::begin_write(pool).await?;
    let changed = catch_up_status_in_tx(&mut tx, session_id).await?;
    if changed {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(changed)
}

/// [`catch_up_status`] inside the caller's write transaction.
async fn catch_up_status_in_tx(
    conn: &mut sqlx::AnyConnection,
    session_id: &str,
) -> anyhow::Result<bool> {
    let Some(row) = read_row(conn, session_id).await? else {
        return Ok(false);
    };
    let status = session_meta(conn, session_id).await?.and_then(|meta| meta.status);
    let Some(row) = status.and_then(|status| set_status(row, status)) else {
        return Ok(false);
    };
    SessionWaitStateStore::upsert_in_tx(conn, &row.to_record()?).await?;
    Ok(true)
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

// ---------------------------------------------------------------------------
// Reads: the inbox, the session list and the session detail copy the row

/// Whether `state`'s server reads each session's wait from its row: a
/// single-user server ([`kept_on`]) whose session store keeps the rows
/// ([`crate::models::SessionStore::wait_state_stream`]). Any other server
/// (a multi-tenant one, one over an in-memory store) reads it as before the
/// rows existed.
pub fn rows_kept(state: &crate::state::AppState) -> bool {
    kept_on(&state.config) && state.session_store.wait_state_stream().is_some()
}

/// The `state` a session with no row shows: its wait is not known yet
/// (`specs/Session-Activity-States.md` § The wait state is kept per
/// session). It is no inbox item, and `GET /api/v1/inbox` counts it as
/// `unknown` until the backfill builds its row.
pub const UNKNOWN_STATE: &str = "unknown";

/// Copy `record`'s projection into a session view's `activity`: whether it
/// needs input, and its `state`, `state_source`, `state_since`, counts and
/// unobservable sources. Nothing is folded and no status is applied: the row
/// was projected with its status when it was written. With no row, the
/// session shows [`UNKNOWN_STATE`] and needs no input.
///
/// A row whose fold knows no state (`state` is `NULL`) leaves the activity's
/// state as it is, as the projection itself does ([`WaitFold::project`]).
pub fn copy_into(activity: &mut SessionActivity, record: Option<&SessionWaitStateRecord>) {
    let Some(record) = record else {
        activity.awaiting_input = false;
        activity.awaiting_input_source = None;
        activity.state = Some(UNKNOWN_STATE.to_string());
        activity.state_source = None;
        activity.state_since = None;
        activity.state_counts = None;
        activity.state_unobservable = None;
        return;
    };
    activity.awaiting_input = record.needs_input;
    if record.needs_input {
        // What opened the wait, from the row alone, so the list and the
        // detail agree on it. A row written before `wait_source` existed
        // names only the request its wait parked under.
        activity.awaiting_input_source =
            record.wait_source.clone().or_else(|| record.request_id.clone());
    } else {
        activity.awaiting_input_source = None;
    }
    if record.state.is_some() {
        activity.state = record.state.clone();
        activity.state_source = record.state_source.clone();
        activity.state_since = record.state_since.and_then(|since| u64::try_from(since).ok());
    }
    if let Some(counts) = record.counts.as_deref() {
        activity.state_counts = serde_json::from_str(counts).ok();
    }
    if let Some(unobservable) = record.unobservable.as_deref() {
        activity.state_unobservable = serde_json::from_str(unobservable).ok();
    }
}

/// Copy each of `sessions`' rows into its activity ([`copy_into`]). A row
/// whose status the `sessions` table has since changed is copied
/// re-projected in memory with that status (the projection its catch-up
/// writes, [`set_status`]), and its catch-up is left to the background
/// ([`catch_up_coalesced`]): a read path writes nothing
/// (REST-Service/API.md HPA-AREQ4; the session list's catch-up held a
/// main-pool connection waiting for the SQLite writer, hff12). A failure to
/// read the rows is logged and leaves the sessions as they are: a read
/// answers without the rows rather than failing.
///
/// A session with no current row is queued for its derivation
/// ([`derive_if_stale`], 0.6.18 HF-waitstate); the read answers without it.
pub async fn copy_rows_into<'a>(
    state: &crate::state::AppState,
    sessions: impl IntoIterator<Item = &'a mut ah_rest_api_contract::Session>,
) {
    let catch_up = |drifted: Vec<String>| {
        for session_id in &drifted {
            catch_up_coalesced(state, session_id);
        }
    };
    // Reads only, on the read pool (HPA-AREQ4); the catch-up writes on the
    // main pool, in the background.
    for session_id in copy_rows_reporting_stale(state.db.read_pool(), sessions, catch_up).await {
        derive_if_stale(state, &session_id, None);
    }
}

/// Whether `session_id` waits for input, from its wait row alone, read on
/// the read pool (HHP-M6: a watch card's first read, which must take no
/// main-pool connection while a restart's appends, folds and fills queue
/// there). `status` is the session's status as the caller holds it (the
/// topic's). A row whose status has drifted from it is re-projected in
/// memory with it (the projection the catch-up writes, [`set_status`], as
/// [`drifted_waits_of`] does for the inbox) and caught up in the background
/// ([`catch_up_in_background`]). No row, or a read that fails: not waiting.
pub async fn awaits_input_of(
    state: &crate::state::AppState,
    session_id: &str,
    status: SessionStatus,
) -> bool {
    let pool = state.db.read_pool().clone();
    let record = match startup_wait(state, session_id) {
        Some(known) => known,
        None => {
            WAIT_ROWS
                .load(database_scope(state), session_id, move |ids| {
                    Box::pin(async move {
                        match SessionWaitStateStore::get_many(&pool, &ids).await {
                            Ok(records) => Some(
                                records
                                    .into_iter()
                                    .map(|record| (record.session_id.clone(), record))
                                    .collect(),
                            ),
                            Err(error) => {
                                tracing::warn!(
                                    "reading the sessions' wait states failed: {error:#}"
                                );
                                None
                            }
                        }
                    })
                })
                .await
        }
    };
    derive_if_stale(state, session_id, record.as_ref());
    awaits_from(state, session_id, record.as_ref(), status)
}

/// Whether `session_id`, with status `status`, waits for input, from its
/// wait row `record` (`None`: it has none, so it doesn't). A row whose status
/// drifted from `status` is re-projected in memory with it, and caught up in
/// the background ([`catch_up_coalesced`]).
pub(crate) fn awaits_from(
    state: &crate::state::AppState,
    session_id: &str,
    record: Option<&ah_local_db::SessionWaitStateRecord>,
    status: SessionStatus,
) -> bool {
    let Some(record) = record else {
        return false;
    };
    if record.status.as_deref() == Some(status.to_string().as_str()) {
        return record.needs_input;
    }
    catch_up_coalesced(state, session_id);
    match WaitStateRow::from_record(record) {
        Ok(row) => match set_status(row, status) {
            Some(row) => row.waiting.is_some(),
            None => waiting_of(record).is_some(),
        },
        // A fold this build cannot read: the row as it is stored.
        Err(_) => record.needs_input,
    }
}

/// A session's card row in organization `org_id`
/// ([`SessionWaitStateStore::card_rows`], HHP-M6): its status, organization,
/// team, wait row and stored usage fold, in one read on the read pool,
/// coalesced with the other reads that arrive at once. With `memo`, the row
/// is kept for the rest of the request ([`ah_hub_metrics::context`]), so the
/// by-id route's checks and the card's first read share one read. A
/// stream's later reads pass `false`: they must see the row as it is then.
/// `Some(None)`: the session has no row; `None`: the read failed.
pub(crate) async fn card_row_of(
    state: &crate::state::AppState,
    org_id: &str,
    session_id: &str,
    memo: bool,
) -> Option<Option<std::sync::Arc<ah_local_db::SessionCardRow>>> {
    type Row = Option<std::sync::Arc<ah_local_db::SessionCardRow>>;
    let key = format!("card_row:{org_id}:{session_id}");
    let context = memo.then(ah_hub_metrics::context::current).flatten();
    if let Some(known) = context.as_ref().and_then(|context| context.memo::<Row>(&key)) {
        return Some((*known).clone());
    }
    // HHP-M3: an ended session's card, cached once read (`crate::ended_cards`):
    // no read, for a later open and for every tick of its stream.
    let db_scope = database_scope(state);
    if let Some(card) = crate::ended_cards::lookup(db_scope, org_id, session_id) {
        let row: Row = Some(card);
        if let Some(context) = context {
            context.remember(&key, std::sync::Arc::new(row.clone()));
        }
        return Some(row);
    }
    let drop_generation = crate::ended_cards::drop_generation(session_id);
    let scope = {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        database_scope(state).hash(&mut hasher);
        org_id.hash(&mut hasher);
        hasher.finish() as usize
    };
    let db = std::sync::Arc::clone(&state.db);
    let org = org_id.to_string();
    let row = CARD_ROWS
        .load(scope, session_id, move |ids| {
            Box::pin(async move {
                match SessionWaitStateStore::card_rows(&db, &org, &ids).await {
                    Ok(rows) => {
                        let mut found = ids
                            .iter()
                            .map(|id| (id.clone(), None))
                            .collect::<std::collections::HashMap<String, Row>>();
                        for row in rows {
                            found.insert(row.session_id.clone(), Some(std::sync::Arc::new(row)));
                        }
                        Some(found)
                    }
                    Err(error) => {
                        tracing::warn!("reading the sessions' card rows failed: {error:#}");
                        None
                    }
                }
            })
        })
        .await?;
    if let Some(found) = &row {
        crate::ended_cards::fill(db_scope, found, drop_generation);
    }
    if let Some(context) = context {
        context.remember(&key, std::sync::Arc::new(row.clone()));
    }
    Some(row)
}

/// The card-row reads, coalesced ([`card_row_of`]).
static CARD_ROWS: std::sync::LazyLock<
    crate::coalesce::Coalescer<Option<std::sync::Arc<ah_local_db::SessionCardRow>>>,
> = std::sync::LazyLock::new(Default::default);

/// How long after the roster's seed its startup facts are trusted
/// ([`take_startup_facts`]): the restart's reconnect batch arrives within it.
/// The wait facts outlive it while a watcher runs
/// ([`crate::wait_facts_watch`]): the window is only for the writes of other
/// processes, which only the watcher sees. The costs always end at it.
pub(crate) const STARTUP_FACTS_WINDOW: std::time::Duration = std::time::Duration::from_secs(30);

/// What the hub read of its seeded sessions at startup, for the restart's
/// reconnect batch (HHP-M6): each card's first read answers from it with no
/// read at all.
struct StartupFacts {
    /// Until when the wait facts are trusted: `None` while a watcher keeps
    /// them ([`crate::wait_facts_watch`]), with no time bound.
    waits_until: Option<std::time::Instant>,
    /// Until when the costs are trusted (the window: no watcher sees an
    /// external fold).
    costs_until: std::time::Instant,
    /// Which take of the facts this is: a watcher keeps only its own.
    generation: u64,
    /// Whether the facts' read finished: the watcher compares every fact
    /// once after it.
    filled: bool,
    /// Each seeded session's wait row (`None`: it has none), dropped when
    /// the row is written in this process.
    waits: std::collections::HashMap<String, Option<ah_local_db::SessionWaitStateRecord>>,
    /// Each seeded session's card cost from its stored usage fold.
    costs: std::collections::HashMap<String, Option<ah_rest_api_contract::SessionListCost>>,
    /// The sessions written while the facts were being read: left out.
    written: std::collections::HashSet<String>,
    /// The sessions the facts were taken for: a committed write of one is
    /// installed ([`install_writes`]).
    seeded: std::collections::HashSet<String>,
    /// The number of the write last installed for each session: an older
    /// write that commits later is not installed over it.
    installed: std::collections::HashMap<String, u64>,
}

impl StartupFacts {
    fn waits_trusted(&self, now: std::time::Instant) -> bool {
        self.waits_until.is_none_or(|until| now < until)
    }
}

/// The takes of the startup facts, numbered ([`StartupFacts::generation`]).
static FACTS_TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Per session, how many times the watcher saw its row written by another
/// connection ([`facts_watch_compare`]). A pending in-process write that
/// was made at another count is not installed: another process wrote the
/// row after it, so the write is no longer the row's state.
static EXTERNAL_EPOCHS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(Default::default);

fn external_epoch(session_id: &str) -> u64 {
    EXTERNAL_EPOCHS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(session_id)
        .copied()
        .unwrap_or(0)
}

static STARTUP_FACTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<usize, StartupFacts>>,
> = std::sync::LazyLock::new(Default::default);

/// [`ah_local_db::SessionWaitStateStore::on_row_written`]'s hook: a row
/// written in this process is no longer a startup fact.
fn wait_row_written(record: &ah_local_db::SessionWaitStateRecord) -> u64 {
    let written = WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    // An ended session's cached card is dropped too, unless the write
    // leaves its wait row as it was (HHP-M3).
    crate::ended_cards::wait_written(record);
    let tracked = {
        let mut facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for facts in facts.values_mut() {
            facts.waits.remove(&record.session_id);
            facts.written.insert(record.session_id.clone());
        }
        !facts.is_empty()
    };
    // A writer that collects its writes ([`collect_writes`]) hands this row
    // back once its transaction committed ([`install_writes`]).
    if tracked && COLLECTED.try_with(|collected| collected.borrow_mut().push(written)).is_ok() {
        let epoch = external_epoch(&record.session_id);
        PENDING_WRITES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(written, (record.clone(), epoch));
    }
    written
}

/// The number of the last wait-row write in this process
/// ([`wait_row_written`]): it orders installs.
static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The rows written by collecting writers, by write number, until their
/// transactions commit (installed) or fail (forgotten), each with its
/// session's external epoch when it was written ([`EXTERNAL_EPOCHS`]).
type PendingWrites = std::collections::HashMap<u64, (ah_local_db::SessionWaitStateRecord, u64)>;

static PENDING_WRITES: std::sync::LazyLock<std::sync::Mutex<PendingWrites>> =
    std::sync::LazyLock::new(Default::default);

tokio::task_local! {
    /// The wait-row writes of the transaction a writer is committing
    /// ([`collect_writes`]).
    static COLLECTED: std::cell::RefCell<Vec<u64>>;
}

/// Run `write`, collecting the numbers of the wait-row writes it makes
/// (HHP-M6: a writer that commits them itself installs them afterwards,
/// [`install_writes`], keeping the startup facts current).
pub(crate) async fn collect_writes<T>(
    write: impl std::future::Future<Output = T>,
) -> (T, Vec<u64>) {
    COLLECTED
        .scope(std::cell::RefCell::new(Vec::new()), async move {
            let out = write.await;
            let written = COLLECTED.with(|collected| std::mem::take(&mut *collected.borrow_mut()));
            (out, written)
        })
        .await
}

/// Run `write` (a transaction its caller commits in it), then install the
/// wait rows it wrote if it succeeded, or forget them if it failed.
pub(crate) async fn installing<T, E>(
    write: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let (result, written) = collect_writes(write).await;
    if result.is_ok() {
        install_writes(&written);
    } else {
        forget_writes(&written);
    }
    result
}

/// How many writes [`collect_writes`] has collected so far in this task.
pub(crate) fn writes_mark() -> usize {
    COLLECTED.try_with(|collected| collected.borrow().len()).unwrap_or(0)
}

/// Forget the writes collected since `mark`: their savepoint rolled back.
pub(crate) fn forget_writes_since(mark: usize) {
    let rolled_back = COLLECTED
        .try_with(|collected| {
            let mut collected = collected.borrow_mut();
            let at = mark.min(collected.len());
            collected.split_off(at)
        })
        .unwrap_or_default();
    forget_writes(&rolled_back);
}

/// Forget `written`: their transaction did not commit, so they stay out of
/// the startup facts (the next read reads the row).
pub(crate) fn forget_writes(written: &[u64]) {
    let mut pending = PENDING_WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for number in written {
        pending.remove(number);
    }
}

/// Install `written` (their transaction committed) into the startup facts
/// that hold their sessions, while they are trusted, each only when it is
/// newer than the write last installed for its session: an older write
/// that commits later does not replace a newer one (HHP-M6, keeping the
/// facts current). A write whose session another connection wrote since
/// (its external epoch moved, [`facts_watch_compare`]) is not installed:
/// its fact stays dropped, and the next card reads the row.
pub(crate) fn install_writes(written: &[u64]) {
    if written.is_empty() {
        return;
    }
    let mut pending = PENDING_WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = std::time::Instant::now();
    for number in written {
        let Some((record, epoch)) = pending.remove(number) else {
            continue;
        };
        // A collected write never re-installs an ended card: it only drops
        // it, when it changed it (HHP-M3).
        crate::ended_cards::wait_written(&record);
        if external_epoch(&record.session_id) != epoch {
            continue;
        }
        for facts in facts.values_mut() {
            if !facts.waits_trusted(now) || !facts.seeded.contains(&record.session_id) {
                continue;
            }
            let last = facts.installed.entry(record.session_id.clone()).or_insert(0);
            if *number > *last {
                *last = *number;
                facts.waits.insert(record.session_id.clone(), Some(record.clone()));
            }
        }
    }
}

/// Read the wait rows and card costs of `session_ids` (the roster's seeded
/// sessions) once, in two reads on the read pool, and trust them for
/// `window` (HHP-M6, approved by hub-perf-lead: the bounded fact). A row
/// written in this process drops its fact ([`wait_row_written`], so the
/// next read reads it). A row written by another process (the daemon, on
/// the same database) is seen by the watcher within one poll
/// ([`crate::wait_facts_watch`], HHP-M3), which keeps the wait facts with no
/// time bound while it runs; without it (PostgreSQL, a database with no
/// file, a watcher that failed) they end at the window, when the cards'
/// reads go to the coalesced batch read again. A cost needs no hook: after
/// a session's first fold, its ledger answers first; the costs always end
/// at the window.
pub(crate) async fn take_startup_facts(
    state: &crate::state::AppState,
    session_ids: &[String],
    window: std::time::Duration,
) {
    take_startup_facts_watched(state, session_ids, window, true).await;
}

/// [`take_startup_facts`], with the watcher started when `watch` (tests
/// take the facts without it, as on a database it cannot watch).
pub(crate) async fn take_startup_facts_watched(
    state: &crate::state::AppState,
    session_ids: &[String],
    window: std::time::Duration,
    watch: bool,
) {
    ah_local_db::SessionWaitStateStore::on_row_written(wait_row_written);
    let scope = database_scope(state);
    // Started before the read (once per database: a running watcher takes
    // this take of the facts on its next tick), so a write by another
    // process after it is compared too: the watcher compares every fact
    // once the read is in. Started with no seeded session too: the
    // ended-card cache needs it (`crate::ended_cards`).
    if watch {
        crate::wait_facts_watch::start(state, scope);
    }
    if session_ids.is_empty() {
        return;
    }
    let generation = FACTS_TAKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let until = std::time::Instant::now() + window;
    STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(
        scope,
        StartupFacts {
            waits_until: Some(until),
            costs_until: until,
            generation,
            filled: false,
            waits: Default::default(),
            costs: Default::default(),
            written: Default::default(),
            seeded: session_ids.iter().cloned().collect(),
            installed: Default::default(),
        },
    );
    let pool = state.db.read_pool();
    let waits = match SessionWaitStateStore::get_many(pool, session_ids).await {
        Ok(records) => {
            let mut waits = session_ids
                .iter()
                .map(|id| (id.clone(), None))
                .collect::<std::collections::HashMap<_, _>>();
            for record in records {
                waits.insert(record.session_id.clone(), Some(record));
            }
            waits
        }
        Err(error) => {
            tracing::warn!("reading the seeded sessions' wait states failed: {error:#}");
            Default::default()
        }
    };
    let costs = match ah_local_db::RecordingSummaries::usage_folds(pool, session_ids).await {
        Ok(folds) => folds
            .into_iter()
            .map(|fold| {
                let cost = crate::recording_summaries::fold_list_cost(fold.usage_fold.as_deref());
                (fold.session_id, cost)
            })
            .collect(),
        Err(error) => {
            tracing::warn!("reading the seeded sessions' usage folds failed: {error:#}");
            Default::default()
        }
    };
    {
        let mut facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(facts) = facts.get_mut(&scope) {
            // Keep what a committed write installed meanwhile; leave out what
            // was written during the read and not (yet) installed.
            for (id, wait) in waits {
                if !facts.written.contains(&id) && !facts.waits.contains_key(&id) {
                    facts.waits.insert(id, wait);
                }
            }
            facts.costs = costs;
            facts.filled = true;
        }
    }
    // And their launchers, which an event stream's open checks: kept on
    // their topics for good (a launcher never changes).
    Box::pin(crate::handlers::sessions::remember_launchers(
        state,
        session_ids,
    ))
    .await;
}

// ---------------------------------------------------------------------------
// The watcher's side of the facts ([`crate::wait_facts_watch`], HHP-M3)
// ---------------------------------------------------------------------------

/// The watcher of take `generation` of `scope`'s facts compared every fact
/// once after the facts' read: the wait facts are trusted with no time
/// bound from now on, if they still are (a fact that ended at its window is
/// never revived). `false` when those facts are gone, replaced or ended
/// (the watcher ends). Until this, the window bounds them.
pub(crate) fn facts_watch_trusted(scope: usize, generation: u64) -> bool {
    let mut facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    match facts.get_mut(&scope) {
        Some(facts)
            if facts.generation == generation && facts.waits_trusted(std::time::Instant::now()) =>
        {
            facts.waits_until = None;
            true
        }
        _ => false,
    }
}

/// The watcher of take `generation` of `scope`'s facts failed: every wait
/// fact ends now (the cards read their rows again), counted.
pub(crate) fn facts_watch_failed(scope: usize, generation: u64) {
    let mut facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(facts) = facts.get_mut(&scope) {
        if facts.generation == generation {
            facts.waits_until = Some(std::time::Instant::now());
            facts.waits.clear();
            ah_hub_metrics::hub().wait_facts_dropped_total.with(&["watcher_failed"]).inc();
        }
    }
}

/// The current take of `scope`'s facts, for its watcher: its generation,
/// the sessions it was taken for, and whether its read finished; `None`
/// when there are none, or they ended (their window passed, or a watcher
/// failure ended them).
pub(crate) fn facts_watch_current(scope: usize) -> Option<(u64, Vec<String>, bool)> {
    let facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let facts = facts
        .get(&scope)
        .filter(|facts| facts.waits_trusted(std::time::Instant::now()))?;
    let mut ids = facts.seeded.iter().cloned().collect::<Vec<_>>();
    ids.sort_unstable();
    Some((facts.generation, ids, facts.filled))
}

/// Compare take `generation` of `scope`'s wait facts with the rows as
/// `stored` (read on the watcher's own connection, without their folds) and
/// drop every fact the table contradicts: a row written by another
/// connection, which no in-process hook saw. Returns how many it dropped.
///
/// A stored row that equals a pending in-process write of its session (one
/// whose transaction committed and whose install has not run yet) is this
/// process's own, and drops nothing. A row that equals neither the fact nor
/// a pending write moves the session's external epoch, so a pending write
/// made before it is not installed over it ([`install_writes`]).
///
/// The race with an install is safe. If the watcher reads the row after an
/// in-process commit and before that commit's install, it finds its own
/// pending write and keeps the fact dropped by the write's hook; the install
/// then puts the current row in. If another process writes the row between
/// an in-process commit and its install, and no tick runs in between, the
/// install puts the in-process row back, and the next tick finds the stored
/// row differs and drops it: such a fact is stale for at most one poll
/// ([`crate::wait_facts_watch::WATCH_INTERVAL`]). It is never kept longer.
/// `last_seen` is the watcher's memory of each row as it last read it.
pub(crate) fn facts_watch_compare(
    scope: usize,
    generation: u64,
    stored: &[ah_local_db::SessionWaitStateRecord],
    last_seen: &mut std::collections::HashMap<String, Option<ah_local_db::SessionWaitStateRecord>>,
) -> usize {
    let stored = stored
        .iter()
        .map(|record| (record.session_id.as_str(), record))
        .collect::<std::collections::HashMap<_, _>>();
    let same = |a: Option<&ah_local_db::SessionWaitStateRecord>,
                b: Option<&ah_local_db::SessionWaitStateRecord>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.same_projection(b),
        _ => false,
    };
    let pending = PENDING_WRITES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(facts) = facts.get_mut(&scope).filter(|facts| facts.generation == generation) else {
        return 0;
    };
    let mut epochs = EXTERNAL_EPOCHS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut dropped = 0;
    let ids = facts.seeded.iter().cloned().collect::<Vec<_>>();
    for id in ids {
        let now = stored.get(id.as_str()).copied();
        let ours = pending
            .values()
            .any(|(record, _)| record.session_id == id && same(Some(record), now));
        let seen_changed = last_seen.get(&id).is_some_and(|seen| !same(seen.as_ref(), now));
        match facts.waits.get(&id) {
            Some(fact) if !ours && !same(fact.as_ref(), now) => {
                facts.waits.remove(&id);
                *epochs.entry(id.clone()).or_insert(0) += 1;
                dropped += 1;
                ah_hub_metrics::hub().wait_facts_dropped_total.with(&["external_write"]).inc();
            }
            None if !ours && seen_changed => {
                *epochs.entry(id.clone()).or_insert(0) += 1;
            }
            _ => {}
        }
        last_seen.insert(id, now.cloned());
    }
    dropped
}

/// `session_id`'s wait row from the startup facts while they are trusted:
/// `Some(None)` when it has none, `None` when they do not answer.
pub(crate) fn startup_wait(
    state: &crate::state::AppState,
    session_id: &str,
) -> Option<Option<ah_local_db::SessionWaitStateRecord>> {
    let facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let facts = facts.get(&database_scope(state))?;
    facts
        .waits_trusted(std::time::Instant::now())
        .then(|| facts.waits.get(session_id).cloned())?
}

/// `session_id`'s card cost from the startup facts while they are trusted.
pub(crate) fn startup_cost(
    state: &crate::state::AppState,
    session_id: &str,
) -> Option<Option<ah_rest_api_contract::SessionListCost>> {
    let facts = STARTUP_FACTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let facts = facts.get(&database_scope(state))?;
    (std::time::Instant::now() < facts.costs_until).then(|| facts.costs.get(session_id).cloned())?
}

/// The watch cards' wait-row reads, coalesced ([`awaits_input_of`]).
static WAIT_ROWS: std::sync::LazyLock<
    crate::coalesce::Coalescer<ah_local_db::SessionWaitStateRecord>,
> = std::sync::LazyLock::new(Default::default);

/// The scope a coalesced read or catch-up of `state` is keyed by: its
/// database, so two databases (tests) never share one.
fn database_scope(state: &crate::state::AppState) -> usize {
    std::sync::Arc::as_ptr(&state.db) as usize
}

/// The drifted rows waiting for [`catch_up_coalesced`]'s task, by database.
/// The drifted ids pending per database, with the pool to write them on.
type PendingCatchUps =
    std::collections::HashMap<usize, (sqlx::AnyPool, std::collections::HashSet<String>)>;

/// The most drifted ids [`catch_up_coalesced`] holds per database
/// (REST-Service/API.md HPA-AREQ4).
const MAX_PENDING_CATCH_UPS: usize = 10_000;

static PENDING_CATCH_UPS: std::sync::LazyLock<std::sync::Mutex<PendingCatchUps>> =
    std::sync::LazyLock::new(Default::default);

/// Catch `session_id`'s drifted row up in the background, coalesced
/// (HHP-M6): one task per database drains every drifted id pending, so each
/// is written once, in [`CATCH_UP_BATCH`] transactions, rather than one
/// write transaction on the main pool per read that saw it drift (a
/// restart's batch of cards, each of which re-reads its row on every
/// change). Counted as `ah_hub_wait_state_catch_ups_total`, its rows and its
/// time.
fn catch_up_coalesced(state: &crate::state::AppState, session_id: &str) {
    let scope = database_scope(state);
    let start = {
        let mut pending = PENDING_CATCH_UPS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let start = !pending.contains_key(&scope);
        let ids = &mut pending
            .entry(scope)
            .or_insert_with(|| (state.db.pool().clone(), std::collections::HashSet::new()))
            .1;
        // Bounded (HPA-AREQ4): a full set queues nothing more; a later read
        // that still sees the row drifted queues it again.
        if ids.len() < MAX_PENDING_CATCH_UPS {
            ids.insert(session_id.to_string());
        }
        start
    };
    if !start {
        return;
    }
    tokio::spawn(async move {
        loop {
            let (pool, ids) = {
                let mut pending =
                    PENDING_CATCH_UPS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some((pool, ids)) = pending.get_mut(&scope) else {
                    return;
                };
                if ids.is_empty() {
                    pending.remove(&scope);
                    return;
                }
                (
                    pool.clone(),
                    std::mem::take(ids).into_iter().collect::<Vec<_>>(),
                )
            };
            let started = std::time::Instant::now();
            let metrics = ah_hub_metrics::hub();
            match installing(catch_up_statuses(&pool, Some(&ids))).await {
                Ok(rows) => {
                    metrics.wait_state_catch_up_rows_total.with(&[]).add(rows as u64);
                }
                Err(error) => tracing::warn!(
                    "catching the wait states up with the session statuses failed: {error:#}"
                ),
            }
            metrics.wait_state_catch_ups_total.with(&[]).inc();
            metrics
                .wait_state_catch_up_ms_total
                .with(&[])
                .add(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        }
    });
}

/// [`copy_rows_into`] for a reader that holds the database's pool rather than
/// the server state (the plugin `sessions.read` source,
/// [`crate::plugin_sessions`]).
pub async fn copy_rows_from_pool_into<'a>(
    pool: &sqlx::AnyPool,
    sessions: impl IntoIterator<Item = &'a mut ah_rest_api_contract::Session>,
) {
    // No server state here: the drifted rows go to the pool's one background
    // catch-up ([`catch_up_in_background`]).
    let catch_up = |drifted: Vec<String>| catch_up_in_background(pool, drifted);
    copy_rows_reporting_stale(pool, sessions, catch_up).await;
}

/// [`copy_rows_from_pool_into`], returning the ids of the sessions whose row
/// is missing or not current ([`is_current`]); none when the rows could not
/// be read.
///
/// A drifted row is copied as its catch-up will write it, and its id is
/// handed to `catch_up` (after the rows are read; never a write here,
/// HPA-AREQ4).
async fn copy_rows_reporting_stale<'a>(
    pool: &sqlx::AnyPool,
    sessions: impl IntoIterator<Item = &'a mut ah_rest_api_contract::Session>,
    catch_up: impl FnOnce(Vec<String>),
) -> Vec<String> {
    let mut sessions = sessions.into_iter().collect::<Vec<_>>();
    if sessions.is_empty() {
        return Vec::new();
    }
    let ids = sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
    // The rows whose status the `sessions` table has since changed, with that
    // status (a status this build does not know is still caught up: the
    // writer decides, and the read shows the row as stored).
    let drift = match SessionWaitStateStore::status_drift(pool, Some(&ids)).await {
        Ok(drift) => drift,
        Err(error) => {
            tracing::warn!("reading the wait states' status drift failed: {error:#}");
            Vec::new()
        }
    };
    let drifted_ids = drift.iter().map(|drift| drift.session_id.clone()).collect::<Vec<_>>();
    let drifted = drift
        .into_iter()
        .filter_map(|drift| {
            SessionStatus::from_wire_str(&drift.session_status)
                .map(|status| (drift.session_id, status))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let records = match SessionWaitStateStore::get_many(pool, &ids).await {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!("reading the sessions' wait states failed: {error:#}");
            return Vec::new();
        }
    };
    let by_id = records
        .iter()
        .map(|record| (record.session_id.as_str(), record))
        .collect::<std::collections::HashMap<_, _>>();
    let mut stale = Vec::new();
    for session in &mut sessions {
        let record = by_id.get(session.id.as_str()).copied();
        if !record.is_some_and(is_current) {
            stale.push(session.id.clone());
        }
        // A drifted row as its catch-up will write it.
        let reprojected = record.and_then(|record| {
            drifted.get(session.id.as_str()).and_then(|status| reprojected(record, status))
        });
        copy_into(&mut session.activity, reprojected.as_ref().or(record));
    }
    if !drifted_ids.is_empty() {
        catch_up(drifted_ids);
    }
    stale
}

/// `record` re-projected with `status`, as [`catch_up_status`] would write
/// it; `None` when the projection leaves it as it is, or the row is one this
/// build cannot read (the stored row is shown until a write decides).
fn reprojected(
    record: &SessionWaitStateRecord,
    status: &SessionStatus,
) -> Option<SessionWaitStateRecord> {
    let row = WaitStateRow::from_record(record).ok()?;
    set_status(row, status.clone())?.to_record().ok()
}

/// The wait `record` says once re-projected with `status`, its session's
/// status in the `sessions` table now (`None`: the session has no row, or
/// it is not known): what [`catch_up_status`] would write, read without
/// writing it (Hub Hot-Path Performance HHP-M3; the drift repair itself
/// runs off the request path, [`crate::inbox_upkeep`]).
pub fn waiting_at_status(
    record: &SessionWaitStateRecord,
    status: Option<&SessionStatus>,
) -> Option<Waiting> {
    let Some(status) = status else {
        return waiting_of(record);
    };
    let row = match WaitStateRow::from_record(record) {
        Ok(row) => row,
        Err(error) => {
            tracing::warn!(session_id = %record.session_id, "an unreadable wait-state row: {error:#}");
            return None;
        }
    };
    match set_status(row, status.clone()) {
        None => waiting_of(record),
        Some(row) => waiting_of(&row.to_record().ok()?),
    }
}

/// The inbox's [`Waiting`] a row holds: `None` when the row needs no input,
/// or holds a wait this build cannot read (logged; the backfill's refold of
/// an older fold version rewrites it).
pub fn waiting_of(record: &SessionWaitStateRecord) -> Option<Waiting> {
    if !record.needs_input {
        return None;
    }
    let read =
        || -> anyhow::Result<Waiting> {
            let kind = record.kind.as_deref().ok_or_else(|| anyhow::anyhow!("no kind")).and_then(
                |kind| {
                    Ok(serde_json::from_value::<ah_inbox::InboxItemKind>(
                        serde_json::Value::String(kind.to_string()),
                    )?)
                },
            )?;
            let since = record
                .entered_at
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("no entered_at"))
                .and_then(|since| Ok(chrono::DateTime::parse_from_rfc3339(since)?))?
                .with_timezone(&chrono::Utc);
            let budget = record.budget.as_deref().map(serde_json::from_str).transpose()?;
            Ok(Waiting {
                kind,
                since,
                question: record.question.clone(),
                request_id: record.request_id.clone(),
                budget,
            })
        };
    match read() {
        Ok(waiting) => Some(waiting),
        Err(error) => {
            tracing::warn!(
                session_id = %record.session_id,
                "a wait-state row's wait does not read: {error:#}"
            );
            None
        }
    }
}

// ---------------------------------------------------------------------------
// The backfill (design note §7)

/// How many sessions the backfill rebuilds at a time.
pub const BACKFILL_BATCH: usize = 8;

/// How long the backfill waits after a pass that found nothing to do before
/// it looks again (rows a live event started for a session without one, a
/// fold version raised by an upgrade).
pub const BACKFILL_IDLE: std::time::Duration = std::time::Duration::from_secs(10);

/// Where the backfill reads a session's history: the server's one ordered
/// stream of its events (module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistorySource {
    /// `session_events`, by `seq`: a server without recordings.
    Store,
    /// The session's `events.ahr` in this recordings directory, by the
    /// record's ordinal in the file: a server that keeps recordings.
    Recordings(std::path::PathBuf),
}

impl HistorySource {
    fn stream(&self) -> Stream {
        match self {
            Self::Store => Stream::Store,
            Self::Recordings(_) => Stream::Recording,
        }
    }
}

/// Where `state`'s server's backfill reads histories; `None` when the server
/// keeps no rows ([`rows_kept`]).
pub fn history_source(state: &crate::state::AppState) -> Option<HistorySource> {
    if !kept_on(&state.config) {
        return None;
    }
    match state.session_store.wait_state_stream()? {
        Stream::Store => Some(HistorySource::Store),
        Stream::Recording => state
            .ahr_event_writers
            .as_ref()
            .map(|writers| HistorySource::Recordings(writers.recordings_dir().to_path_buf())),
    }
}

/// A row the backfill built from a session's whole history, and the version
/// of the row it read before it read the history: it is written only over
/// that version ([`commit_rebuilt`]).
#[derive(Debug, Clone)]
pub struct RebuiltRow {
    pub record: SessionWaitStateRecord,
    pub expected_version: Option<i64>,
}

/// A session's wait-relevant history, in the session's order, and the marks
/// a row folded from it has reached on each stream.
struct History {
    events: Vec<SessionEvent>,
    store_seq: i64,
    recording_seq: i64,
}

/// The wait-relevant events of `session_id`'s `session_events`, each at its
/// `seq`, decoded as the hook decodes an append.
async fn store_events(
    pool: &sqlx::AnyPool,
    session_id: &str,
) -> anyhow::Result<Vec<(i64, SessionEvent)>> {
    let stored = ah_local_db::SessionEventStore::new(pool).read_after(session_id, 0).await?;
    Ok(stored
        .into_iter()
        .filter_map(|stored| {
            let event = stored
                .payload
                .as_deref()
                .and_then(|payload| serde_json::from_str::<SessionEvent>(payload).ok())?;
            WaitFold::is_relevant(&event).then_some((stored.seq, event))
        })
        .collect())
}

/// `session_id`'s wait-relevant history in `source`; `None` when it cannot
/// be read now.
///
/// On a server without recordings it is `session_events` in `seq` order. On
/// a server with recordings it is the session's `events.ahr` merged with its
/// `session_events` and sorted by time, as every reader of a session's
/// history merges them (`merge_session_event_sources`): the recording alone
/// can miss a store event whose mirror failed and holds a delivery at the
/// place the journal projected it, not where it happened (review of
/// milestone M16, findings 1 and 2). The recording mark is the number of the
/// file's agent events read, so the maintainer goes on from the first record
/// after them; a record appended while the history was read is applied by
/// the maintainer then, and the fold tolerates an event applied twice
/// (earliest start kept, latest release wins).
async fn history_of(
    pool: &sqlx::AnyPool,
    source: &HistorySource,
    session_id: &str,
    caller: &'static str,
) -> anyhow::Result<Option<History>> {
    crate::handlers::sessions::count_history_load("wait_state", caller, session_id);
    match source {
        HistorySource::Store => {
            let events = store_events(pool, session_id).await?;
            Ok(Some(History {
                store_seq: events.iter().map(|(seq, _)| *seq).max().unwrap_or(0),
                recording_seq: 0,
                events: events.into_iter().map(|(_, event)| event).collect(),
            }))
        }
        HistorySource::Recordings(dir) => {
            let dir = dir.clone();
            let id = session_id.to_string();
            let Some((recorded, recording_seq)) = tokio::task::spawn_blocking(move || {
                crate::recording_summaries::recording_wait_events(&dir, &id)
            })
            .await?
            else {
                return Ok(None);
            };
            let stored = store_events(pool, session_id).await?;
            let events = crate::handlers::sessions::merge_session_event_sources(
                stored.into_iter().map(|(_, event)| event).collect(),
                recorded.into_iter().map(|(_, event)| event).collect(),
            );
            Ok(Some(History {
                events,
                store_seq: 0,
                recording_seq,
            }))
        }
    }
}

/// What a rebuild of `session_id`'s row starts from: its row now (read
/// first, so a write after it makes [`commit_rebuilt`] refuse the rebuild), an
/// empty `backfill` row projected with the session's status (the `sessions`
/// row's, else its recording's), and that status.
async fn empty_row_of(
    pool: &sqlx::AnyPool,
    session_id: &str,
) -> anyhow::Result<(
    Option<SessionWaitStateRecord>,
    WaitStateRow,
    Option<SessionStatus>,
)> {
    let current = SessionWaitStateStore::get(pool, session_id).await?;
    let meta = {
        let mut conn = pool.acquire().await?;
        session_meta(&mut conn, session_id).await?
    };
    let status = match &meta {
        Some(meta) => meta.status.clone(),
        None => ah_local_db::RecordingSummaries::get(pool, session_id)
            .await?
            .and_then(|summary| summary.status)
            .as_deref()
            .and_then(SessionStatus::from_wire_str),
    };
    let (org_id, team_id) = meta.map_or((None, None), |meta| (meta.org_id, meta.team_id));
    let row = WaitStateRow::empty(
        session_id,
        org_id,
        team_id,
        status.clone(),
        WaitStateOrigin::Backfill,
    );
    Ok((current, row, status))
}

/// `row` (empty, projected with the status) as the session's row, from its
/// status alone: it keeps the stream marks the current row had (none: 0), so
/// an event that still comes is folded over it as over any row.
fn status_only(
    mut row: WaitStateRow,
    current: Option<&SessionWaitStateRecord>,
) -> anyhow::Result<RebuiltRow> {
    if let Some(current) = current {
        row.store_seq = current.store_seq;
        row.recording_seq = current.recording_seq;
    }
    Ok(RebuiltRow {
        record: row.to_record()?,
        expected_version: current.map(|current| current.version),
    })
}

/// `session_id`'s row from its status alone ([`status_only`]) when that
/// status is still one `accept` takes; `None` otherwise (it changed since the
/// caller decided).
async fn rebuild_from_status(
    pool: &sqlx::AnyPool,
    session_id: &str,
    accept: impl Fn(&SessionStatus) -> bool,
) -> anyhow::Result<Option<RebuiltRow>> {
    let (current, row, status) = empty_row_of(pool, session_id).await?;
    if !status.as_ref().is_some_and(accept) {
        return Ok(None);
    }
    Ok(Some(status_only(row, current.as_ref())?))
}

/// Rebuild `session_id`'s row from its whole history in `source`
/// (`origin = backfill`), projected with the session's status (the
/// `sessions` row's, else its recording's). The row's version is read
/// before the history, so a write since then makes [`commit_rebuilt`]
/// refuse it. `None` when the history cannot be read now.
///
/// A `cancelled` or `reclaimed` session's row comes from its status alone,
/// with no replay (0.6.18 HF-waitstate): those statuses end every wait
/// ([`crate::inbox::dismisses`]), so its history cannot put it in the inbox.
/// The row keeps the stream marks it had (none: 0), so an event that still
/// comes is folded over it as over any row.
pub async fn rebuild_row(
    pool: &sqlx::AnyPool,
    source: &HistorySource,
    session_id: &str,
    caller: &'static str,
) -> anyhow::Result<Option<RebuiltRow>> {
    let (current, mut row, status) = empty_row_of(pool, session_id).await?;
    if status.as_ref().is_some_and(crate::inbox::dismisses) {
        return Ok(Some(status_only(row, current.as_ref())?));
    }
    let Some(history) = history_of(pool, source, session_id, caller).await? else {
        return Ok(None);
    };
    // Folded in the history's order; the positions only order the replay,
    // the marks are the history's own.
    for (index, event) in history.events.iter().enumerate() {
        let pos = i64::try_from(index).unwrap_or(i64::MAX - 1) + 1;
        if let Some(next) = advance(
            Some(row.clone()),
            session_id,
            source.stream(),
            pos,
            event,
            status.as_ref(),
        ) {
            row = next;
        }
    }
    row.store_seq = history.store_seq;
    row.recording_seq = history.recording_seq;
    // The other stream's mark stays: its events are not this replay's.
    if let Some(current) = &current {
        match source.stream() {
            Stream::Store => row.recording_seq = current.recording_seq,
            Stream::Recording => row.store_seq = current.store_seq,
        }
    }
    Ok(Some(RebuiltRow {
        record: row.to_record()?,
        expected_version: current.map(|current| current.version),
    }))
}

/// Write a [`RebuiltRow`] if the row is still the version it was built over
/// and its session still exists; `false` otherwise (a live event, a status
/// change or a deletion came in between, and is kept). Returns whether it
/// was written.
pub async fn commit_rebuilt(pool: &sqlx::AnyPool, rebuilt: &RebuiltRow) -> anyhow::Result<bool> {
    Ok(
        SessionWaitStateStore::replace_if_unchanged(
            pool,
            &rebuilt.record,
            rebuilt.expected_version,
        )
        .await?,
    )
}

/// What one [`backfill_pass`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackfillPass {
    /// Sessions whose row it rebuilt and wrote.
    pub built: usize,
    /// Sessions it rebuilt but did not write, because the row changed while
    /// it read the history: tried again by a later pass.
    pub overtaken: usize,
    /// Sessions whose history could not be read now: left for the next idle
    /// period (`skipped`).
    pub unreadable: usize,
    /// The rests it took ([`crate::background_pace::Pace`]): one after each
    /// session it read or checked, so the pass is paced like the recordings'
    /// backfill.
    pub rested: usize,
    /// Old ended sessions it checked for a stored operator-wait event
    /// ([`SessionWaitStateStore::operator_wait_check`]), replayed or not.
    pub checked: usize,
    /// Of those, the sessions with none, whose row it wrote from their
    /// status alone (no replay), so no later start checks them again.
    pub from_status: usize,
    /// Sessions taken from the lazy queue whose row was already current:
    /// not replayed.
    pub current: usize,
}

impl BackfillPass {
    /// Whether the pass found any session to rebuild or check.
    pub fn found_work(&self) -> bool {
        self.built + self.overtaken + self.unreadable + self.checked + self.current > 0
    }
}

/// The most ids [`LazyQueue`] holds; a read past it drops the oldest, which a
/// later read queues again.
pub const LAZY_QUEUE_BOUND: usize = 256;

/// The ended sessions a read found without a current row (none, `partial`, or
/// of another [`WAIT_FOLD_VERSION`]), oldest first, for the backfill to derive
/// one at a time on its own task (0.6.18 HF-waitstate): an ended session's
/// wait state is derived on its first read, not at start. Bounded
/// ([`LAZY_QUEUE_BOUND`]), drops the oldest when full, and never holds an id
/// twice.
#[derive(Default)]
pub struct LazyQueue {
    ids: std::sync::Mutex<LazyIds>,
    wake: tokio::sync::Notify,
}

#[derive(Default)]
struct LazyIds {
    order: std::collections::VecDeque<String>,
    queued: std::collections::HashSet<String>,
}

impl LazyQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, LazyIds> {
        self.ids.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Queue `session_id` (nothing when it is queued already), dropping the
    /// oldest id when the queue is full. Wakes the backfill.
    pub fn push(&self, session_id: &str) {
        let metrics = ah_hub_metrics::hub();
        let len = {
            let mut ids = self.lock();
            if ids.queued.contains(session_id) {
                return;
            }
            if ids.order.len() >= LAZY_QUEUE_BOUND {
                if let Some(oldest) = ids.order.pop_front() {
                    ids.queued.remove(&oldest);
                    metrics.wait_state_lazy_total.with(&["dropped"]).inc();
                }
            }
            ids.queued.insert(session_id.to_string());
            ids.order.push_back(session_id.to_string());
            ids.order.len()
        };
        metrics.wait_state_lazy_queued.with(&[]).set(len as f64);
        self.wake.notify_one();
    }

    /// The oldest queued id, if any.
    fn pop(&self) -> Option<String> {
        let (id, len) = {
            let mut ids = self.lock();
            let id = ids.order.pop_front()?;
            ids.queued.remove(&id);
            (id, ids.order.len())
        };
        ah_hub_metrics::hub().wait_state_lazy_queued.with(&[]).set(len as f64);
        Some(id)
    }

    /// How many ids are queued.
    pub fn len(&self) -> usize {
        self.lock().order.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The lazy queue of each database (tests run several servers in one
/// process).
static LAZY_QUEUES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<usize, Arc<LazyQueue>>>,
> = std::sync::LazyLock::new(Default::default);

/// `state`'s database's [`LazyQueue`].
pub fn lazy_queue(state: &crate::state::AppState) -> Arc<LazyQueue> {
    let mut queues = LAZY_QUEUES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(queues.entry(database_scope(state)).or_default())
}

/// Whether `record` is a row the backfill would leave as it is: complete
/// (not `partial`) and of this build's [`WAIT_FOLD_VERSION`].
fn is_current(record: &SessionWaitStateRecord) -> bool {
    record.origin != WaitStateOrigin::Partial && record.fold_version == WAIT_FOLD_VERSION
}

/// After a read of `session_id`'s row (`record`, `None`: it has none), queue
/// the session for its derivation when the row is missing or stale (0.6.18
/// HF-waitstate). The read itself answers at once from what is there: no
/// row reads as [`UNKNOWN_STATE`], with no inbox item, and counts in the
/// inbox's `unknown`, until the backfill has derived it and wakes the
/// inbox's readers.
pub(crate) fn derive_if_stale(
    state: &crate::state::AppState,
    session_id: &str,
    record: Option<&SessionWaitStateRecord>,
) {
    if record.is_some_and(is_current) || !rows_kept(state) {
        return;
    }
    lazy_queue(state).push(session_id);
}

/// How the backfill treats a session of `status` with no current row at start
/// (0.6.18 HF-waitstate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtStart {
    /// Not ended: derived first.
    Live,
    /// `cancelled` or `reclaimed`: every wait is over, so its row comes from
    /// the status alone ([`rebuild_row`]), with no replay.
    StatusOnly,
    /// `stopped` or `interrupted`: the execution ended, not the session, so
    /// any wait it held is still open (NI-OD5); derived at start, whatever
    /// its age.
    Dormant,
    /// Another final status (`completed`, `failed`, `finished`): only a
    /// question, permission gate, login or approval outlives it, so it is
    /// replayed at start only when its stored events hold one; else its row
    /// comes from its status alone (not waiting), once.
    IfOperatorWait,
}

fn at_start(status: &SessionStatus) -> AtStart {
    if !status.is_terminal() {
        AtStart::Live
    } else if crate::inbox::dismisses(status) {
        AtStart::StatusOnly
    } else if crate::inbox::ends_only_the_execution(status) {
        AtStart::Dormant
    } else {
        AtStart::IfOperatorWait
    }
}

/// The stored spelling of every status `at_start` puts in `class`.
fn statuses_at_start(class: AtStart) -> Vec<String> {
    crate::roster::ALL_STATUSES
        .into_iter()
        .filter(|status| at_start(status) == class)
        .map(crate::models::DatabaseSessionStore::session_status_to_string)
        .collect()
}

/// How many old ended sessions one page of the operator-wait sweep reads.
const SWEEP_PAGE: i64 = 64;

/// The most ended sessions the sweep checks in one pass (0.6.18
/// HF-waitstate2). The checks run outside the pass's replay batch, so the
/// replays of the live and recently ended sessions never starve them.
pub const SWEEP_CHECKS_PER_PASS: usize = 64;

/// The most sessions the sweep holds for a replay; it stops advancing while
/// the list is full, so none is skipped.
const EAGER_REPLAYS_MAX: usize = 1024;

/// The replay slots of a pass kept for the lazy queue when it holds work, so
/// a read is served even while the other tiers always have work.
pub const LAZY_MIN_SLOTS: usize = 2;

/// The read rate the operator-wait checks keep to, in bytes per second of
/// `session_events` rows read (estimated, [`Backfill::row_bytes`]): a
/// background trickle beside the hub's own reads (0.6.18 HF-waitstate). The
/// one place the rate is set. SQLite reads through the page cache (no
/// `O_DIRECT`), so the one-time pass over the old sessions' events (~40 GB
/// on production) also passes through it; a lower rate gives the hub's hot
/// pages more time between evictions.
pub const OPERATOR_WAIT_CHECK_BYTES_PER_SEC: u64 = 2 << 20;

/// The bytes per event row the sweep budgets when the database gives no
/// estimate ([`SessionWaitStateStore::event_row_bytes_estimate`]).
const DEFAULT_ROW_BYTES: u64 = 1024;

/// What the backfill keeps between its passes.
pub struct Backfill {
    /// Sessions whose history could not be read: passed over until the next
    /// idle period.
    pub skipped: std::collections::HashSet<String>,
    /// The sessions reads found without a current row.
    lazy: Arc<LazyQueue>,
    /// Where the sweep of the old `completed`/`failed`/`finished` sessions
    /// for an operator wait is: the last checked `(started_at, id)`.
    sweep_after: Option<(String, String)>,
    /// Whether that sweep reached the end. It runs once per process: a
    /// session that ends later is derived while it is recent.
    swept: bool,
    /// The bytes one event row read costs, estimated once.
    row_bytes: Option<u64>,
    /// Sessions the sweep checked and found need a replay (a possible wait),
    /// replayed right after the live ones (0.6.18 HF-waitstate2).
    eager_replays: std::collections::VecDeque<String>,
    /// The ended sessions without a current row when the sweep began, and
    /// how many it has checked: the sweep's progress gauge.
    sweep_total: Option<u64>,
    sweep_checked: u64,
}

impl Backfill {
    /// The backfill of `state`'s server, with its database's lazy queue.
    pub fn for_server(state: &crate::state::AppState) -> Self {
        Self::with_queue(lazy_queue(state))
    }

    /// A backfill that drains `lazy`.
    pub fn with_queue(lazy: Arc<LazyQueue>) -> Self {
        Self {
            skipped: std::collections::HashSet::new(),
            lazy,
            sweep_after: None,
            swept: false,
            row_bytes: None,
            eager_replays: std::collections::VecDeque::new(),
            sweep_total: None,
            sweep_checked: 0,
        }
    }
}

/// What the operator-wait check says of an old `completed`, `failed` or
/// `finished` session (0.6.18 HF-waitstate).
enum CheckVerdict {
    /// A stored event opens a wait for the operator: replay.
    Wait,
    /// Its history is provably all in `session_events` (no recording file and
    /// no recording summary) and none opens a wait: its row may come from its
    /// status alone.
    Clear,
    /// Its recording is summarized completely by a version 2 summary, which
    /// kept the inbox's fold ([`crate::inbox::WaitFold`]): the fold decides,
    /// projected with the session's status (a wait: replay; none: from the
    /// status alone).
    Summary(Box<crate::inbox::WaitFold>),
    /// It has a recording no summary answers for (none, a version 3 one that
    /// keeps no fold, a stalled or partial one): replay. Production's
    /// history is in the recordings (`session_events` holds almost nothing),
    /// so an empty store says nothing of what the recording holds.
    Unknown,
}

impl CheckVerdict {
    fn label(&self) -> &'static str {
        match self {
            Self::Wait => "matched",
            Self::Clear => "clear",
            Self::Summary(_) => "summary",
            Self::Unknown => "unknown",
        }
    }
}

/// The operator-wait check of `session_id` and the store rows it read
/// ([`CheckVerdict`]). Reads the session's stored event kinds, its
/// recording summary and the recording file's length; never the recording.
async fn operator_wait_verdict(
    pool: &sqlx::AnyPool,
    source: &HistorySource,
    session_id: &str,
) -> anyhow::Result<(CheckVerdict, u64)> {
    let check = SessionWaitStateStore::operator_wait_check(pool, session_id).await?;
    if check.matched {
        return Ok((CheckVerdict::Wait, check.rows));
    }
    let summary = ah_local_db::RecordingSummaries::get(pool, session_id).await?;
    let file_len = match source {
        HistorySource::Recordings(dir) => {
            tokio::fs::metadata(crate::ahr_events::events_ahr_path(dir, session_id))
                .await
                .ok()
                .map(|metadata| metadata.len())
        }
        HistorySource::Store => None,
    };
    let verdict = match (summary, file_len) {
        (None, None) => CheckVerdict::Clear,
        (Some(summary), Some(len)) => match summarized_wait(&summary, len) {
            Some(fold) => CheckVerdict::Summary(Box::new(fold)),
            None => CheckVerdict::Unknown,
        },
        _ => CheckVerdict::Unknown,
    };
    Ok((verdict, check.rows))
}

/// The inbox's fold a version 2 recording summary kept (its `fold_state`'s
/// `wait`), when the summary covers the whole recording now `file_len` bytes
/// long: current, not stalled, folded to its end, and the file unchanged
/// since. `None` otherwise, or when the fold cannot be read.
fn summarized_wait(
    summary: &ah_local_db::RecordingSummaryRecord,
    file_len: u64,
) -> Option<crate::inbox::WaitFold> {
    let whole = !summary.stalled
        && crate::recording_summaries::fold_current(summary.fold_version)
        && summary.folded_offset == summary.recording_len
        && u64::try_from(summary.recording_len).ok() == Some(file_len);
    if !whole {
        return None;
    }
    let state: serde_json::Value = serde_json::from_str(&summary.fold_state).ok()?;
    serde_json::from_value(state.get("wait")?.clone()).ok()
}

/// Whether a backfill batch is full.
fn full(batch: &[(String, &'static str)]) -> bool {
    batch.len() >= BACKFILL_BATCH
}

/// Add `ids` to `batch` (as `caller`), up to [`BACKFILL_BATCH`], passing
/// over those skipped or already in it.
fn take_into(
    batch: &mut Vec<(String, &'static str)>,
    ids: Vec<String>,
    skipped: &std::collections::HashSet<String>,
    caller: &'static str,
) {
    for id in ids {
        if full(batch) {
            return;
        }
        if !skipped.contains(&id) && !batch.iter().any(|(queued, _)| *queued == id) {
            batch.push((id, caller));
        }
    }
}

/// [`take_into`], up to `cap` sessions in all.
fn take_up_to(
    batch: &mut Vec<(String, &'static str)>,
    ids: Vec<String>,
    skipped: &std::collections::HashSet<String>,
    caller: &'static str,
    cap: usize,
) {
    for id in ids {
        if batch.len() >= cap {
            return;
        }
        take_into(batch, vec![id], skipped, caller);
    }
}

/// The sweep's progress gauge (`ah_hub_wait_state_sweep_sessions`).
fn publish_sweep(backfill: &Backfill) {
    let metrics = ah_hub_metrics::hub();
    let checked = backfill.sweep_checked;
    let pending = if backfill.swept {
        0
    } else {
        backfill.sweep_total.unwrap_or(0).saturating_sub(checked)
    };
    metrics.wait_state_sweep_sessions.with(&["checked"]).set(checked as f64);
    metrics.wait_state_sweep_sessions.with(&["pending"]).set(pending as f64);
    metrics
        .wait_state_sweep_sessions
        .with(&["replays_queued"])
        .set(backfill.eager_replays.len() as f64);
}

/// Up to [`SWEEP_CHECKS_PER_PASS`] ended sessions without a current row,
/// newest first from where the sweep is, each decided without a replay where
/// it can be (0.6.18 HF-waitstate2):
///
/// - `cancelled`/`reclaimed`: its row from its status;
/// - `completed`/`failed`/`finished`: the operator-wait check
///   ([`operator_wait_verdict`]); its row from its status when the check
///   proves no wait;
/// - `stopped`/`interrupted`: any of its waits outlives the status, so only
///   a complete version 2 summary's fold, projected with the status, can
///   prove none.
///
/// Every other session goes to the sweep's replay list. The checks read at
/// most [`OPERATOR_WAIT_CHECK_BYTES_PER_SEC`] (estimated).
async fn sweep_checks(
    pool: &sqlx::AnyPool,
    source: &HistorySource,
    backfill: &mut Backfill,
    pace: &crate::background_pace::Pace,
    pass: &mut BackfillPass,
) -> anyhow::Result<()> {
    let ended = [
        AtStart::StatusOnly,
        AtStart::Dormant,
        AtStart::IfOperatorWait,
    ]
    .into_iter()
    .flat_map(statuses_at_start)
    .collect::<Vec<_>>();
    // Not the sessions that ended within the prompt cache's lifetime: those
    // are replayed whole (the pass's third tier).
    let since = (chrono::Utc::now() - crate::cache_warmth::cold_after())
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    if backfill.sweep_total.is_none() {
        let total = SessionWaitStateStore::count_missing_or_stale_in_statuses(
            pool,
            &ended,
            &since,
            WAIT_FOLD_VERSION,
        )
        .await?;
        backfill.sweep_total = Some(u64::try_from(total).unwrap_or(0));
    }
    let page = SessionWaitStateStore::missing_or_stale_ended_before_after(
        pool,
        &ended,
        Some(&since),
        backfill.sweep_after.as_ref().map(|(at, id)| (at.as_str(), id.as_str())),
        i64::try_from(SWEEP_CHECKS_PER_PASS).unwrap_or(SWEEP_PAGE),
        WAIT_FOLD_VERSION,
    )
    .await?;
    if page.len() < SWEEP_CHECKS_PER_PASS {
        backfill.swept = true;
    }
    let row_bytes = match backfill.row_bytes {
        Some(bytes) => bytes,
        None => {
            let bytes = SessionWaitStateStore::event_row_bytes_estimate(pool)
                .await?
                .unwrap_or(DEFAULT_ROW_BYTES);
            backfill.row_bytes = Some(bytes);
            bytes
        }
    };
    let metrics = ah_hub_metrics::hub();
    for (id, started_at) in page {
        if backfill.eager_replays.len() >= EAGER_REPLAYS_MAX {
            // Not advanced: the rest of the page is checked once replays
            // free the list.
            backfill.swept = false;
            break;
        }
        if backfill.skipped.contains(&id) || backfill.eager_replays.contains(&id) {
            backfill.sweep_after = Some((started_at, id));
            continue;
        }
        let started = std::time::Instant::now();
        let mut rows = 0;
        // A dismissal ends every wait: its row from its status, unchecked.
        let mut decided = rebuild_from_status(pool, &id, crate::inbox::dismisses).await?;
        if decided.is_none() {
            let (verdict, read) = operator_wait_verdict(pool, source, &id).await?;
            rows = read;
            metrics.wait_state_operator_wait_checks_total.with(&[verdict.label()]).inc();
            decided = match &verdict {
                CheckVerdict::Clear => {
                    rebuild_from_status(pool, &id, |status| {
                        at_start(status) == AtStart::IfOperatorWait
                    })
                    .await?
                }
                CheckVerdict::Summary(fold) => {
                    rebuild_from_status(pool, &id, |status| {
                        matches!(at_start(status), AtStart::IfOperatorWait | AtStart::Dormant)
                            && fold.waiting_in(Some(status)).is_none()
                    })
                    .await?
                }
                CheckVerdict::Wait | CheckVerdict::Unknown => None,
            };
        }
        match decided {
            Some(rebuilt) => {
                if commit_rebuilt(pool, &rebuilt).await? {
                    pass.from_status += 1;
                }
            }
            None => backfill.eager_replays.push_back(id.clone()),
        }
        let read_bytes = rows.saturating_mul(row_bytes);
        metrics.wait_state_operator_wait_check_bytes_total.with(&[]).add(read_bytes);
        pace.rest_after(started.elapsed()).await;
        let budget = std::time::Duration::from_secs_f64(
            read_bytes as f64 / OPERATOR_WAIT_CHECK_BYTES_PER_SEC as f64,
        );
        if let Some(rest) = budget.checked_sub(started.elapsed()) {
            tokio::time::sleep(rest).await;
        }
        pass.rested += 1;
        pass.checked += 1;
        backfill.sweep_checked += 1;
        backfill.sweep_after = Some((started_at, id));
    }
    Ok(())
}

/// One pass of the backfill (0.6.18 HF-waitstate, HF-waitstate2).
///
/// First the sweep's checks, outside the replay batch: up to
/// [`SWEEP_CHECKS_PER_PASS`] ended sessions without a current row are each
/// decided without a replay where they can be ([`sweep_checks`]), and the
/// rest go to the sweep's replay list. Before HF-waitstate2 the checks only
/// ran when the batch had a free slot, and on production the live and
/// recently ended sessions always filled it: the sweep never checked a
/// session, so an old unanswered question never reached the inbox.
///
/// Then up to [`BACKFILL_BATCH`] replays of sessions with no row, a
/// `partial` one or one of an older [`WAIT_FOLD_VERSION`], in this order,
/// with [`LAZY_MIN_SLOTS`] of them kept for the lazy queue when it holds
/// work:
///
/// 1. the active sessions (their rows are the ones the inbox and the cards
///    need);
/// 2. the sweep's replay list: ended sessions that may still wait;
/// 3. the sessions that ended within the prompt cache's lifetime
///    ([`crate::cache_warmth::cold_after`], 1 h), every `partial` row, and the
///    recording-only sessions whose recording changed within it;
/// 4. the sessions a read found without a current row (the [`LazyQueue`]),
///    oldest read first, each replayed only if its row is still not current
///    (`wait_state_lazy`).
///
/// A session not reached yet (and an old recording-only one, whose events
/// are not in the store) is derived on its first read (4). Before it is, it
/// reads as [`UNKNOWN_STATE`] and counts in the inbox's `unknown`
/// ([`SessionWaitStateStore::progress`]). Each session is rebuilt from its
/// history and written over the version it read ([`rebuild_row`],
/// [`commit_rebuilt`]). Sessions in `skipped` (their history could not be
/// read in an earlier pass) are passed over, and those this pass cannot read
/// are added to it.
///
/// Paced ([`crate::background_pace::Pace`]): one session at a time, with a
/// rest after each of three times its work (longer while the pool is busy),
/// so the pass takes about a quarter of a core and of the database. The
/// first start of a server whose sessions have no rows yet (an upgrade to
/// the persisted wait state: every session of a hub, ~29.5k on production)
/// replayed every history back to back, unpaced, and with the recordings'
/// refolds starved the hub (PIN 25.3, rolled back 2026-11-30).
pub async fn backfill_pass(
    pool: &sqlx::AnyPool,
    source: &HistorySource,
    backfill: &mut Backfill,
) -> anyhow::Result<BackfillPass> {
    let limit = i64::try_from(BACKFILL_BATCH + backfill.skipped.len()).unwrap_or(i64::MAX);
    let pace = crate::background_pace::Pace::new(Some(pool.clone()));
    let mut pass = BackfillPass::default();
    let mut batch: Vec<(String, &'static str)> = Vec::with_capacity(BACKFILL_BATCH);
    const EAGER: &str = "wait_state_backfill";
    // A replay the operator-wait check decided: paced by its recording's
    // bytes too.
    const CHECKED: &str = "wait_state_check";

    // The sweep's checks, before and outside the replay batch (0.6.18
    // HF-waitstate2): on production the live and recently ended sessions
    // always had replays queued, and checks that waited for a free slot never
    // ran, so an old unanswered question never reached the inbox.
    if !backfill.swept {
        sweep_checks(pool, source, backfill, &pace, &mut pass).await?;
    }

    // The replays. The lazy queue keeps up to `LAZY_MIN_SLOTS` of them.
    let reserved = LAZY_MIN_SLOTS.min(backfill.lazy.len());
    let others = BACKFILL_BATCH - reserved;
    // 1. The active sessions.
    let live = statuses_at_start(AtStart::Live);
    let ids =
        SessionWaitStateStore::missing_or_stale_in_statuses(pool, &live, limit, WAIT_FOLD_VERSION)
            .await?;
    take_up_to(&mut batch, ids, &backfill.skipped, EAGER, others);
    // 2. The ended sessions the sweep found may still wait (an operator's
    // wait, or any wait of a stopped or interrupted one).
    while batch.len() < others {
        let Some(id) = backfill.eager_replays.pop_front() else {
            break;
        };
        take_up_to(&mut batch, vec![id], &backfill.skipped, CHECKED, others);
    }
    // 3. Those within the prompt cache's lifetime, and the partial rows.
    if batch.len() < others {
        let since = chrono::Utc::now() - crate::cache_warmth::cold_after();
        let ids = SessionWaitStateStore::missing_or_stale_ended_since(
            pool,
            &since.to_rfc3339_opts(SecondsFormat::Secs, true),
            limit,
            WAIT_FOLD_VERSION,
        )
        .await?;
        take_up_to(&mut batch, ids, &backfill.skipped, EAGER, others);
        if batch.len() < others {
            let ids = SessionWaitStateStore::recording_only_missing_or_stale_since(
                pool,
                since.timestamp_millis(),
                limit,
                WAIT_FOLD_VERSION,
            )
            .await?;
            take_up_to(&mut batch, ids, &backfill.skipped, EAGER, others);
        }
    }
    // 4. The sessions reads found without a current row.
    while !full(&batch) {
        let Some(id) = backfill.lazy.pop() else {
            break;
        };
        match SessionWaitStateStore::get(pool, &id).await? {
            Some(record) if is_current(&record) => {
                pass.current += 1;
                ah_hub_metrics::hub().wait_state_lazy_total.with(&["current"]).inc();
            }
            _ => take_into(&mut batch, vec![id], &backfill.skipped, "wait_state_lazy"),
        }
    }
    publish_sweep(backfill);
    for (session_id, caller) in batch {
        let started = std::time::Instant::now();
        // The work: the history's replay and the row's write. `None`: the
        // history could not be read; `Some(written)`.
        let outcome = match rebuild_row(pool, source, &session_id, caller).await? {
            Some(rebuilt) => Some(commit_rebuilt(pool, &rebuilt).await?),
            None => None,
        };
        pace.rest_after(started.elapsed()).await;
        if caller == CHECKED {
            // The recording it read, at the checks' read rate.
            let bytes = match source {
                HistorySource::Recordings(dir) => {
                    tokio::fs::metadata(crate::ahr_events::events_ahr_path(dir, &session_id))
                        .await
                        .map_or(0, |metadata| metadata.len())
                }
                HistorySource::Store => 0,
            };
            ah_hub_metrics::hub()
                .wait_state_operator_wait_check_bytes_total
                .with(&[])
                .add(bytes);
            let budget = std::time::Duration::from_secs_f64(
                bytes as f64 / OPERATOR_WAIT_CHECK_BYTES_PER_SEC as f64,
            );
            if let Some(rest) = budget.checked_sub(started.elapsed()) {
                tokio::time::sleep(rest).await;
            }
        }
        pass.rested += 1;
        let result = match outcome {
            Some(true) => {
                pass.built += 1;
                "derived"
            }
            Some(false) => {
                pass.overtaken += 1;
                "overtaken"
            }
            None => {
                pass.unreadable += 1;
                backfill.skipped.insert(session_id);
                "unreadable"
            }
        };
        if caller == "wait_state_lazy" {
            ah_hub_metrics::hub().wait_state_lazy_total.with(&[result]).inc();
        }
    }
    Ok(pass)
}

/// Start the backfill of `state`'s server, when it keeps rows
/// ([`history_source`]): passes of [`backfill_pass`] until one finds nothing
/// to do, then one every [`BACKFILL_IDLE`], or as soon as a read queues a
/// session ([`LazyQueue`]). A pass that wrote rows wakes the inbox's readers.
/// Its progress is `GET /api/v1/inbox`'s `backfill` and `unknown`
/// ([`SessionWaitStateStore::progress`]): `unknown` counts the sessions not
/// derived yet, the old ended ones left to their first read among them.
pub fn start_backfill(state: &crate::state::AppState) -> Option<tokio::task::JoinHandle<()>> {
    let source = history_source(state)?;
    let pool = state.db.pool().clone();
    let changed = state.inbox.change_signal();
    let mut backfill = Backfill::for_server(state);
    Some(tokio::spawn(async move {
        loop {
            match backfill_pass(&pool, &source, &mut backfill).await {
                Ok(pass) if pass.found_work() => {
                    if pass.built > 0 {
                        changed.notify_waiters();
                    } else if pass.checked == 0 && pass.current == 0 {
                        // Every session of the batch was overtaken by a live
                        // write or unreadable: let the writers go on first.
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
                Ok(_) => {
                    // Nothing left: a history unreadable before is tried
                    // again after the idle period. A change of what a
                    // session waits on (an event the store reports, a fold
                    // of the maintainer) ends the wait early: a delivery or
                    // a failed mirror marks its row for rebuilding just
                    // before it. So does a read that queues a session.
                    backfill.skipped.clear();
                    let woken = changed.notified();
                    let queued = backfill.lazy.wake.notified();
                    tokio::select! {
                        () = tokio::time::sleep(BACKFILL_IDLE) => {}
                        () = woken => {}
                        () = queued => {}
                    }
                }
                Err(error) => {
                    tracing::warn!("the wait-state backfill failed: {error:#}");
                    tokio::time::sleep(BACKFILL_IDLE).await;
                }
            }
        }
    }))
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
    /// The wait's source comes from the fold, so the detail of a server
    /// without rows and the row agree on it: the latest park's request while
    /// a wait holds, none after a resume.
    #[test]
    fn test_the_fold_keeps_the_waits_source() {
        let source = |events: &[SessionEvent]| {
            let mut fold = WaitFold::default();
            let mut activity = SessionActivity::default();
            for event in events {
                fold.apply(event);
            }
            fold.project(&mut activity, Some(&SessionStatus::Running));
            activity.awaiting_input_source
        };
        let login = SessionEvent::login_required("login-req-1", "anthropic", "cli", at(1));
        assert_eq!(
            source(std::slice::from_ref(&login)).as_deref(),
            Some("login-req-1")
        );
        let resumed = SessionEvent::session_resumed(SessionDeliverer::Human, at(2));
        assert_eq!(
            source(&[login.clone(), resumed.clone()]),
            None,
            "no wait, no source"
        );
        assert_eq!(
            source(&[login, resumed, question(3)]).as_deref(),
            Some("q-1"),
            "the next wait's own"
        );
    }

    /// A row written before `wait_source` existed shows the request its wait
    /// parked under.
    #[test]
    fn test_a_row_without_a_wait_source_shows_its_request() {
        let row = advance(
            Some(WaitStateRow::empty(
                "s",
                None,
                None,
                Some(SessionStatus::Running),
                WaitStateOrigin::Live,
            )),
            "s",
            Stream::Store,
            1,
            &question(1),
            None,
        )
        .expect("the question parks");
        let mut record = row.to_record().expect("record");
        assert_eq!(record.wait_source.as_deref(), Some("q-1"));
        record.wait_source = None;
        let mut activity = SessionActivity::default();
        copy_into(&mut activity, Some(&record));
        assert!(activity.awaiting_input);
        assert_eq!(activity.awaiting_input_source.as_deref(), Some("q-1"));
    }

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
                untrusted: false,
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
                untrusted: false,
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
                untrusted: false,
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
                untrusted: false,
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
                untrusted: false,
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

    /// M16 review finding 3: the catch-up re-projects a row with the status
    /// its session has when the row is written, not the one its drift query
    /// read: a status written in between is not overwritten with the older.
    #[tokio::test]
    async fn the_status_catch_up_writes_the_status_the_session_has_now() {
        let db = database().await;
        let pool = db.pool();
        ah_local_db::models::test_insert_minimal_session_row(
            pool,
            "s",
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await
        .expect("insert");
        create_live(pool, "s", None, None, Some(SessionStatus::Running)).await.unwrap();
        sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = 's'")
            .execute(pool)
            .await
            .unwrap();
        let drift = SessionWaitStateStore::status_drift(pool, None).await.unwrap();
        assert_eq!(drift.len(), 1);
        assert_eq!(drift[0].session_status, "completed");
        // A newer status lands between the drift query and the write.
        sqlx::query("UPDATE sessions SET status = 'stopped' WHERE id = 's'")
            .execute(pool)
            .await
            .unwrap();
        let ids = drift.into_iter().map(|drift| drift.session_id).collect::<Vec<_>>();
        assert_eq!(catch_up_drift(pool, &ids).await.unwrap(), 1);
        let row = SessionWaitStateStore::get(pool, "s").await.unwrap().expect("row");
        assert_eq!(
            row.status.as_deref(),
            Some("stopped"),
            "the newer status stays"
        );
    }

    /// An event appended for a session the `sessions` table no longer has
    /// (it raced the session's deletion) starts no row: the deletion removed
    /// the row, and a `partial` one would bring the session back as unknown.
    #[tokio::test]
    async fn an_event_racing_a_deletion_starts_no_row() {
        let db = database().await;
        let (kind, payload) =
            ah_rest_api_contract::durable_session_event(&question(1)).expect("durable form");
        let hooked =
            ah_local_db::SessionEventStore::new(db.pool()).with_hook(Some(WaitStateHook::shared()));
        hooked.append("deleted", &kind, Some(&payload)).await.expect("append");
        assert!(
            SessionWaitStateStore::get(db.pool(), "deleted").await.unwrap().is_none(),
            "no session, no row"
        );
        ah_local_db::models::test_insert_minimal_session_row(
            db.pool(),
            "kept",
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await
        .expect("insert");
        hooked.append("kept", &kind, Some(&payload)).await.expect("append");
        let row = SessionWaitStateStore::get(db.pool(), "kept").await.unwrap().expect("row");
        assert!(
            row.needs_input,
            "a live session's event still starts its row"
        );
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
            untrusted: false,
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
            untrusted: false,
            events: vec![(2, resumed(2))],
        };
        assert!(!advance_recording_in_tx(&mut tx, "s", &stale, None).await.unwrap());
        tx.rollback().await.unwrap();
        assert!(SessionWaitStateStore::get(db.pool(), "s").await.unwrap().is_none());
    }
}

#[cfg(test)]
mod startup_facts_tests {
    use std::sync::Arc;
    use std::time::Duration;

    use ah_rest_api_contract::SessionStatus;

    use super::*;

    /// A hub state on a file database (its read pool apart from its main
    /// pool), in `dir`.
    async fn file_state(dir: &std::path::Path) -> crate::state::AppState {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        let url = format!("sqlite:{}", dir.join("hub.sqlite").display());
        state.db = Arc::new(
            ah_local_db::Database::open(&url, &Default::default())
                .await
                .expect("a file database"),
        );
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        state
    }

    /// A running session's wait row, written as another process would:
    /// plain SQL, which no hook sees.
    async fn write_row_elsewhere(state: &crate::state::AppState, id: &str, needs_input: bool) {
        sqlx::query(
            "INSERT INTO session_wait_state (session_id, org_id, needs_input, status, fold, \
             fold_version, origin, updated_at) VALUES (?, ?, ?, 'running', '{}', 0, 'test', \
             '2026-11-28T00:00:00Z') ON CONFLICT(session_id) DO UPDATE SET \
             needs_input = excluded.needs_input",
        )
        .bind(id)
        .bind(ah_local_db::DEFAULT_TENANT_ID)
        .bind(i64::from(needs_input))
        .execute(state.db.pool())
        .await
        .expect("a wait row");
    }

    async fn hold(pool: &sqlx::AnyPool) -> Vec<sqlx::pool::PoolConnection<sqlx::Any>> {
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await.expect("a connection"));
        }
        held
    }

    const AT_ONCE: Duration = Duration::from_millis(100);

    async fn waits(state: &crate::state::AppState, id: &str) -> bool {
        awaits_input_of(state, id, SessionStatus::Running).await
    }

    /// HHP-M6: within the window, the seeded sessions' wait rows come from
    /// the startup facts with no read: every connection of both pools held,
    /// a waiting session and one without a row answer at once. Revert check:
    /// a session the facts do not hold waits for the read pool.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn startup_facts_answer_with_no_read_within_the_window() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "facts-waiting", true).await;
        write_row_elsewhere(&state, "facts-not-held", true).await;
        let ids = vec!["facts-waiting".to_string(), "facts-no-row".to_string()];
        take_startup_facts(&state, &ids, STARTUP_FACTS_WINDOW).await;
        let _main = hold(state.db.pool()).await;
        let _read = hold(state.db.read_pool()).await;
        assert!(
            tokio::time::timeout(AT_ONCE, waits(&state, "facts-waiting"))
                .await
                .expect("no read"),
            "the waiting session's fact"
        );
        assert!(
            !tokio::time::timeout(AT_ONCE, waits(&state, "facts-no-row"))
                .await
                .expect("no read"),
            "no row: not waiting"
        );
        assert!(
            tokio::time::timeout(AT_ONCE, waits(&state, "facts-not-held")).await.is_err(),
            "a session the facts do not hold reads its row"
        );
    }

    /// HHP-M6: a row written in this process (through `upsert_in_tx`) is no
    /// longer a startup fact: the next read reads the row and sees the write.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_in_process_write_drops_the_startup_fact() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "facts-written", true).await;
        take_startup_facts(&state, &["facts-written".to_string()], STARTUP_FACTS_WINDOW).await;
        assert!(waits(&state, "facts-written").await, "the fact: waiting");
        let mut record =
            SessionWaitStateStore::get_many(state.db.pool(), &["facts-written".to_string()])
                .await
                .expect("read")
                .pop()
                .expect("the row");
        record.needs_input = false;
        let mut tx = state.db.pool().begin().await.expect("a transaction");
        SessionWaitStateStore::upsert_in_tx(&mut tx, &record).await.expect("the write");
        tx.commit().await.expect("commit");
        assert!(
            startup_wait(&state, "facts-written").is_none(),
            "the fact is dropped"
        );
        assert!(!waits(&state, "facts-written").await, "the row as written");
    }

    /// HHP-M6: another process's write (plain SQL, no hook) may be served
    /// stale within the window, and is seen once the window ends, when the
    /// cards read their rows again. Without a watcher (as on PostgreSQL):
    /// with one, the write is seen within one poll instead, which may come
    /// before this test's first read (HHP-M3,
    /// `another_connections_write_drops_the_watched_fact_within_one_poll`).
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn after_the_window_another_connections_write_is_seen() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "facts-elsewhere", true).await;
        let window = Duration::from_millis(200);
        take_startup_facts_watched(&state, &["facts-elsewhere".to_string()], window, false).await;
        write_row_elsewhere(&state, "facts-elsewhere", false).await;
        assert!(
            waits(&state, "facts-elsewhere").await,
            "within the window, the fact (bounded staleness)"
        );
        tokio::time::sleep(window + Duration::from_millis(50)).await;
        assert!(
            !waits(&state, "facts-elsewhere").await,
            "after the window, the row as the other connection wrote it"
        );
    }

    /// A wait row read back with `needs_input` set as given, written in this
    /// process (through `upsert_in_tx`) in a transaction that commits.
    async fn write_in_process(
        state: &crate::state::AppState,
        id: &str,
        needs_input: bool,
    ) -> Result<(), sqlx::Error> {
        let mut record = SessionWaitStateStore::get_many(state.db.pool(), &[id.to_string()])
            .await
            .expect("read")
            .pop()
            .expect("the row");
        record.needs_input = needs_input;
        let mut tx = state.db.pool().begin().await?;
        SessionWaitStateStore::upsert_in_tx(&mut tx, &record).await.expect("the write");
        tx.commit().await
    }

    /// HHP-M6, keeping the facts current: a write that commits is installed,
    /// so the card answers the new state with no read (both pools held).
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_committed_write_is_installed_in_the_startup_facts() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "facts-current", true).await;
        take_startup_facts(&state, &["facts-current".to_string()], STARTUP_FACTS_WINDOW).await;
        installing(write_in_process(&state, "facts-current", false))
            .await
            .expect("committed");
        let _main = hold(state.db.pool()).await;
        let _read = hold(state.db.read_pool()).await;
        assert!(
            !tokio::time::timeout(AT_ONCE, waits(&state, "facts-current"))
                .await
                .expect("answered from the installed row, no read"),
            "the committed state"
        );
    }

    /// HHP-M6: a write whose transaction does not commit is not installed;
    /// its fact stays dropped and the card reads the row (the revert check:
    /// with both pools held it waits).
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_rolled_back_write_is_not_installed() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "facts-rolled-back", true).await;
        take_startup_facts(
            &state,
            &["facts-rolled-back".to_string()],
            STARTUP_FACTS_WINDOW,
        )
        .await;
        let rolled_back = installing(async {
            let mut record = SessionWaitStateStore::get_many(
                state.db.pool(),
                &["facts-rolled-back".to_string()],
            )
            .await
            .expect("read")
            .pop()
            .expect("the row");
            record.needs_input = false;
            let mut tx = state.db.pool().begin().await.expect("a transaction");
            SessionWaitStateStore::upsert_in_tx(&mut tx, &record).await.expect("the write");
            drop(tx);
            Err::<(), &str>("rolled back")
        })
        .await;
        assert!(rolled_back.is_err());
        assert!(
            startup_wait(&state, "facts-rolled-back").is_none(),
            "not installed"
        );
        let _main = hold(state.db.pool()).await;
        let _read = hold(state.db.read_pool()).await;
        assert!(
            tokio::time::timeout(AT_ONCE, waits(&state, "facts-rolled-back")).await.is_err(),
            "the card reads the row"
        );
    }

    /// HHP-M6: two committed writes installed out of order keep the newer.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn out_of_order_commits_keep_the_newer_write() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "facts-ordered", true).await;
        take_startup_facts(&state, &["facts-ordered".to_string()], STARTUP_FACTS_WINDOW).await;
        let (older, older_writes) =
            collect_writes(write_in_process(&state, "facts-ordered", true)).await;
        older.expect("committed");
        let (newer, newer_writes) =
            collect_writes(write_in_process(&state, "facts-ordered", false)).await;
        newer.expect("committed");
        install_writes(&newer_writes);
        install_writes(&older_writes);
        let installed = startup_wait(&state, "facts-ordered").flatten().expect("installed");
        assert!(
            !installed.needs_input,
            "the newer write, not the older one installed later"
        );
    }

    // -----------------------------------------------------------------------
    // The startup facts' watcher (HHP-M3, `crate::wait_facts_watch`)
    // -----------------------------------------------------------------------

    use crate::wait_facts_watch::WATCH_INTERVAL;

    /// Wait for the watcher to complete `n` more ticks (at most 30 s, a bound
    /// only a stuck watcher reaches): "within one poll" is checked as "by the
    /// second completed tick after the write", whatever the host's load.
    async fn watcher_ticks(n: u64) {
        let start = crate::wait_facts_watch::ticks();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while crate::wait_facts_watch::ticks() < start + n {
            assert!(std::time::Instant::now() < deadline, "the watcher ticks");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Whether `state`'s wait facts are watched: compared once after their
    /// read, with no time bound since.
    fn watched(state: &crate::state::AppState) -> bool {
        STARTUP_FACTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&database_scope(state))
            .is_some_and(|facts| facts.filled && facts.waits_until.is_none())
    }

    async fn until(what: &str, bound: Duration, condition: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + bound;
        while !condition() {
            assert!(
                std::time::Instant::now() < deadline,
                "{what} within {bound:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The facts of `ids` taken and watched.
    async fn watched_facts(state: &crate::state::AppState, ids: &[&str]) {
        let ids = ids.iter().map(|id| (*id).to_string()).collect::<Vec<_>>();
        take_startup_facts(state, &ids, STARTUP_FACTS_WINDOW).await;
        until("the facts are watched", Duration::from_secs(5), || {
            watched(state)
        })
        .await;
    }

    /// Another connection writes `kind` into `id`'s row, as another process
    /// would: plain SQL, no hook.
    async fn write_kind_elsewhere(state: &crate::state::AppState, id: &str, kind: &str) {
        sqlx::query("UPDATE session_wait_state SET kind = ? WHERE session_id = ?")
            .bind(kind)
            .bind(id)
            .execute(state.db.pool())
            .await
            .expect("the other connection's write");
    }

    fn fact(
        state: &crate::state::AppState,
        id: &str,
    ) -> Option<Option<ah_local_db::SessionWaitStateRecord>> {
        startup_wait(state, id)
    }

    fn external_drops() -> u64 {
        ah_hub_metrics::hub().wait_facts_dropped_total.with(&["external_write"]).get()
    }

    /// (a) HHP-M3: a write from another connection (another process's
    /// shape, which no hook sees) drops the watched fact within one poll,
    /// counted, and the card then reads the row as written.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn another_connections_write_drops_the_watched_fact_within_one_poll() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "watch-external", true).await;
        watched_facts(&state, &["watch-external"]).await;
        assert!(
            fact(&state, "watch-external").flatten().is_some_and(|row| row.needs_input),
            "the fact"
        );
        let drops = external_drops();
        write_row_elsewhere(&state, "watch-external", false).await;
        // The tick that runs after the write commits sees data_version move.
        watcher_ticks(2).await;
        assert!(
            fact(&state, "watch-external").is_none(),
            "dropped by the second tick after the write"
        );
        assert!(external_drops() > drops, "counted");
        assert!(!waits(&state, "watch-external").await, "the row as written");
    }

    /// (b) HHP-M3: in-process writes keep fanout's install path: the fact
    /// stays current with no read, and the watcher, which sees the commit
    /// move `data_version`, does not drop it. An install delayed past
    /// several watcher ticks ends with the current row, never the old one.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_watcher_keeps_in_process_installs_even_when_delayed() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "watch-own", true).await;
        watched_facts(&state, &["watch-own"]).await;
        let (committed, written) =
            collect_writes(write_in_process(&state, "watch-own", false)).await;
        committed.expect("committed");
        // Ticks run between the commit and its install: they find this
        // process's own pending write.
        watcher_ticks(3).await;
        install_writes(&written);
        let installed = fact(&state, "watch-own");
        assert!(
            installed.is_none() || installed.clone().flatten().is_some_and(|row| !row.needs_input),
            "the current row or none, never the old one: {installed:?}"
        );
        assert!(
            installed.flatten().is_some_and(|row| !row.needs_input),
            "the install is kept: the watcher saw this process's own write"
        );
        watcher_ticks(3).await;
        let _main = hold(state.db.pool()).await;
        let _read = hold(state.db.read_pool()).await;
        assert!(
            !tokio::time::timeout(AT_ONCE, waits(&state, "watch-own"))
                .await
                .expect("answered from the fact, no read"),
            "the committed state, still a fact after the watcher's ticks"
        );
    }

    /// (c) HHP-M3: watched facts answer after their window.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn watched_facts_outlive_their_window() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "watch-window", true).await;
        let window = Duration::from_secs(1);
        take_startup_facts(&state, &["watch-window".to_string()], window).await;
        until("the facts are watched", window, || watched(&state)).await;
        tokio::time::sleep(window + WATCH_INTERVAL).await;
        assert!(
            fact(&state, "watch-window").flatten().is_some_and(|row| row.needs_input),
            "still a fact after the window"
        );
        let _main = hold(state.db.pool()).await;
        let _read = hold(state.db.read_pool()).await;
        assert!(
            tokio::time::timeout(AT_ONCE, waits(&state, "watch-window"))
                .await
                .expect("answered from the fact, no read"),
            "the fact"
        );
    }

    /// (d) HHP-M3, the revert check of (c): with no watcher the facts end
    /// at their window, and the card reads the row (with both pools held it
    /// waits).
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unwatched_facts_end_at_their_window() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "watch-none", true).await;
        let window = Duration::from_millis(200);
        take_startup_facts_watched(&state, &["watch-none".to_string()], window, false).await;
        assert!(
            fact(&state, "watch-none").is_some(),
            "a fact within the window"
        );
        tokio::time::sleep(window + WATCH_INTERVAL).await;
        assert!(fact(&state, "watch-none").is_none(), "no fact after it");
        let _main = hold(state.db.pool()).await;
        let _read = hold(state.db.read_pool()).await;
        assert!(
            tokio::time::timeout(AT_ONCE, waits(&state, "watch-none")).await.is_err(),
            "the card reads the row"
        );
    }

    /// (e) HHP-M3: a watcher that cannot open its connection ends every
    /// wait fact at once, counted.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_failed_watcher_ends_the_facts_at_once() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        write_row_elsewhere(&state, "watch-failed", true).await;
        take_startup_facts_watched(
            &state,
            &["watch-failed".to_string()],
            STARTUP_FACTS_WINDOW,
            false,
        )
        .await;
        assert!(fact(&state, "watch-failed").is_some(), "a fact");
        let failures =
            ah_hub_metrics::hub().wait_facts_dropped_total.with(&["watcher_failed"]).get();
        let missing = format!(
            "sqlite:{}?mode=ro",
            tmp.path().join("no-such-dir/hub.sqlite").display()
        );
        let missing = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect_lazy(&missing)
            .expect("a lazy pool");
        crate::wait_facts_watch::start_at(&state, database_scope(&state), missing)
            .expect("no watcher runs for this database yet")
            .await
            .expect("the watcher's task");
        assert!(fact(&state, "watch-failed").is_none(), "the facts ended");
        assert!(
            ah_hub_metrics::hub().wait_facts_dropped_total.with(&["watcher_failed"]).get()
                > failures,
            "counted"
        );
    }

    /// (f) HHP-M3: another connection writes the row between an in-process
    /// commit and that commit's install. When a watcher tick runs before the
    /// install, the install is not made; when none does, the install's row
    /// is dropped by the next tick. The in-process row is never kept past
    /// one poll.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_external_write_between_a_commit_and_its_install_wins() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let state = file_state(tmp.path()).await;
        for id in ["watch-race-ticked", "watch-race-unticked"] {
            write_row_elsewhere(&state, id, true).await;
        }
        watched_facts(&state, &["watch-race-ticked", "watch-race-unticked"]).await;
        let stale = |id: &str| {
            fact(&state, id)
                .flatten()
                .is_some_and(|row| row.kind.as_deref() != Some("external"))
        };

        // A tick between the external write and the install.
        let (committed, written) =
            collect_writes(write_in_process(&state, "watch-race-ticked", false)).await;
        committed.expect("committed");
        write_kind_elsewhere(&state, "watch-race-ticked", "external").await;
        watcher_ticks(3).await;
        install_writes(&written);
        assert!(
            fact(&state, "watch-race-ticked").is_none(),
            "not installed over the other connection's write"
        );

        // No tick in between: the install's row lasts at most one poll.
        let (committed, written) =
            collect_writes(write_in_process(&state, "watch-race-unticked", false)).await;
        committed.expect("committed");
        write_kind_elsewhere(&state, "watch-race-unticked", "external").await;
        install_writes(&written);
        watcher_ticks(2).await;
        assert!(
            !stale("watch-race-unticked"),
            "the installed row is dropped by the second tick after the install"
        );
        assert!(
            !waits(&state, "watch-race-unticked").await,
            "the card answers the row as stored"
        );
    }
}
