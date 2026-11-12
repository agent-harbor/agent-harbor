// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording summaries kept as recordings are written
//! (`specs/Session-Activity-States.md` § "Recording summaries are kept as
//! recordings are written"; agent-harbor#673).
//!
//! The session list and the inbox read what a session's recording says (its
//! status, activity and wait state, agent, model and prompt) from the
//! session's `recording_summaries` row ([`ah_local_db::RecordingSummaries`]),
//! never from its `events.ahr`. Before, every `GET /api/v1/sessions` decoded
//! the recording of every session it listed.
//!
//! [`RecordingSummaryMaintainer`] keeps the rows:
//!
//! * The writer registry tells it of every change to a session's recording
//!   (the release of the session's events lock,
//!   [`crate::ahr_events::AhrEventWriterRegistry::set_recording_summaries`]).
//!   It then folds the blocks appended since the row's position into the
//!   row's fold ([`SessionEventsTail::resume`]) and writes the row in one
//!   statement. One fold per session at a time; a change during a fold makes
//!   one more fold after it. Folds run on the blocking pool,
//!   [`FOLDS_AT_ONCE`] at a time, and no request waits for one.
//! * A recording that is not the one the row followed (another file, shorter,
//!   other first bytes or other bytes before the row's offset) is folded
//!   again from its start, and a gone or deleted one loses its row.
//! * The backfill ([`RecordingSummaryMaintainer::backfill`]), at start-up and
//!   every [`RESCAN_INTERVAL`], folds every recording whose row is missing,
//!   follows another file, has another length or modification time, or was
//!   written by an older [`FOLD_VERSION`]: the recordings written before the
//!   rows existed, and changes whose notification was lost.
//!
//! Only a single-user server lists sessions from their recordings, so only
//! one keeps the rows ([`start`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ah_domain_types::agent::AgentChoice;
use ah_local_db::{RecordingSummaries, RecordingSummaryRecord};
use ah_rest_api_contract::SessionStatus;
use ah_rest_api_contract::types::SessionActivity;
use chrono::{DateTime, SecondsFormat, Utc};
use tracing::{debug, warn};

use crate::ahr_events::{self, SessionEventsTail, TailBlock, TailPosition};
use crate::handlers::sessions::LegacySessionEventSummary;
use crate::state::AppState;

/// The version of the fold's rules. Raise it when the fold
/// ([`LegacySessionEventSummary::observe`]) or what a row holds changes: the
/// backfill then folds every recording again from its start.
pub const FOLD_VERSION: i64 = 1;

/// How many recordings are folded at once, on the blocking pool, where the
/// session event streams and the history loads decode too.
pub const FOLDS_AT_ONCE: usize = 2;

/// How often the backfill compares every recording with its row.
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Keeps each recording's summary row as the recording is written (module
/// docs).
pub struct RecordingSummaryMaintainer {
    pool: sqlx::AnyPool,
    recordings_dir: PathBuf,
    /// Where folds are spawned: a notification can come from any thread
    /// that writes a recording, including the blocking pool's.
    runtime: tokio::runtime::Handle,
    /// The sessions with a fold queued or running, each with whether a
    /// change arrived since that fold started.
    folding: Mutex<HashMap<String, bool>>,
    folds: tokio::sync::Semaphore,
    /// Held across a fold's check for the deletion marker and its row write,
    /// and across [`forget`]'s removal of a row: a fold that read the
    /// recording before its session was deleted cannot write the row back
    /// after the deletion removed it.
    row_writes: tokio::sync::Mutex<()>,
    /// Told when [`Self::folding`] empties, for [`Self::settle`].
    settled: tokio::sync::Notify,
    /// Told when the maintainer is dropped, which ends the backfill task.
    dropped: Arc<tokio::sync::Notify>,
}

impl Drop for RecordingSummaryMaintainer {
    fn drop(&mut self) {
        // A stored permit: the backfill task may not be waiting yet.
        self.dropped.notify_one();
    }
}

impl std::fmt::Debug for RecordingSummaryMaintainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingSummaryMaintainer")
            .field("recordings_dir", &self.recordings_dir)
            .finish_non_exhaustive()
    }
}

/// Start keeping the recording summaries of `state`'s server, when it lists
/// sessions from their recordings (a single-user server with a recordings
/// directory, read-only replay servers included, whose lists read the rows
/// too): install the maintainer in the writer registry and start the
/// backfill, now and every [`RESCAN_INTERVAL`]. The backfill task ends when
/// the maintainer is dropped with the registry, so it needs no abort handle.
/// Returns whether this call started it.
pub fn start(state: &AppState) -> bool {
    if !crate::handlers::sessions::allow_unscoped_sessions(state) {
        return false;
    }
    let Some(registry) = state.ahr_event_writers.as_ref() else {
        return false;
    };
    let maintainer = Arc::new(RecordingSummaryMaintainer::new(
        state.db.pool().clone(),
        registry.recordings_dir().to_path_buf(),
        tokio::runtime::Handle::current(),
    ));
    if !registry.set_recording_summaries(Arc::clone(&maintainer)) {
        return false;
    }
    let dropped = Arc::clone(&maintainer.dropped);
    let maintainer = Arc::downgrade(&maintainer);
    tokio::spawn(async move {
        loop {
            let Some(current) = maintainer.upgrade() else {
                return;
            };
            if let Err(error) = current.backfill().await {
                warn!("comparing the recordings with their summaries failed: {error:#}");
            }
            drop(current);
            tokio::select! {
                () = tokio::time::sleep(RESCAN_INTERVAL) => {}
                () = dropped.notified() => return,
            }
        }
    });
    true
}

impl RecordingSummaryMaintainer {
    /// A maintainer of the summaries in `pool` of the recordings in
    /// `recordings_dir`, spawning its folds on `runtime`.
    pub fn new(
        pool: sqlx::AnyPool,
        recordings_dir: PathBuf,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            pool,
            recordings_dir,
            runtime,
            folding: Mutex::new(HashMap::new()),
            folds: tokio::sync::Semaphore::new(FOLDS_AT_ONCE),
            row_writes: tokio::sync::Mutex::new(()),
            settled: tokio::sync::Notify::new(),
            dropped: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// `session_id`'s recording may have changed: fold it, after the fold
    /// running now, if any. Never blocks.
    pub fn notify(self: &Arc<Self>, session_id: &str) {
        {
            let mut folding = self.folding.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Some(changed) = folding.get_mut(session_id) {
                *changed = true;
                return;
            }
            folding.insert(session_id.to_string(), false);
        }
        let maintainer = Arc::clone(self);
        let session_id = session_id.to_string();
        self.runtime
            .spawn(async move { maintainer.fold_until_current(session_id).await });
    }

    /// Fold `session_id`'s recording until no change arrived during the last
    /// fold.
    async fn fold_until_current(self: Arc<Self>, session_id: String) {
        loop {
            match self.folds.acquire().await {
                Ok(_permit) => self.fold(&session_id).await,
                // Never closed.
                Err(_) => return,
            }
            let mut folding = self.folding.lock().unwrap_or_else(|poison| poison.into_inner());
            match folding.get_mut(&session_id) {
                Some(changed) if *changed => *changed = false,
                _ => {
                    folding.remove(&session_id);
                    if folding.is_empty() {
                        self.settled.notify_waiters();
                    }
                    return;
                }
            }
        }
    }

    async fn fold(&self, session_id: &str) {
        if let Err(error) = self.try_fold(session_id).await {
            warn!(
                session_id = %session_id,
                "keeping the summary of a recording failed: {error:#}"
            );
        }
    }

    async fn try_fold(&self, session_id: &str) -> anyhow::Result<()> {
        if !ahr_events::is_safe_session_id_component(session_id) {
            return Ok(());
        }
        let stored = RecordingSummaries::get(&self.pool, session_id).await?;
        let recordings_dir = self.recordings_dir.clone();
        let owned_id = session_id.to_string();
        let folded =
            tokio::task::spawn_blocking(move || fold_recording(&recordings_dir, &owned_id, stored))
                .await?;
        let _row_writes = self.row_writes.lock().await;
        match folded {
            Folded::Unchanged => {}
            Folded::Gone => RecordingSummaries::delete(&self.pool, session_id).await?,
            // Deleted while it was read ([`forget`]).
            Folded::Row(_)
                if crate::session_deletion::recording_marked_deleted(
                    &self.recordings_dir,
                    session_id,
                ) =>
            {
                RecordingSummaries::delete(&self.pool, session_id).await?;
            }
            Folded::Row(row) => {
                RecordingSummaries::upsert(&self.pool, ah_local_db::DEFAULT_TENANT_ID, &row)
                    .await?;
            }
        }
        Ok(())
    }

    /// Compare every recording with its row and fold each one that differs:
    /// no row, another file, another length or modification time, an older
    /// [`FOLD_VERSION`], or a row whose recording is gone or deleted. The
    /// folds run in the background like any other; [`Self::settle`] waits
    /// for them.
    pub async fn backfill(self: &Arc<Self>) -> anyhow::Result<()> {
        let recordings_dir = self.recordings_dir.clone();
        let recordings =
            tokio::task::spawn_blocking(move || recordings_in(&recordings_dir)).await??;
        let positions = RecordingSummaries::positions(&self.pool)
            .await?
            .into_iter()
            .map(|position| (position.session_id.clone(), position))
            .collect::<HashMap<_, _>>();
        let mut seen = HashSet::new();
        let mut differing = 0_usize;
        for recording in recordings {
            seen.insert(recording.session_id.clone());
            let position = positions.get(&recording.session_id);
            let current = match (&position, recording.deleted) {
                // A deleted session's recording has no row.
                (None, true) => true,
                (Some(_), true) | (None, false) => false,
                (Some(position), false) => {
                    position.fold_version == FOLD_VERSION
                        && Some(&position.file_identity) == recording.identity.as_ref()
                        && position.recording_len == recording.len
                        && position.recording_modified_ms == recording.modified_ms
                }
            };
            if !current {
                differing += 1;
                self.notify(&recording.session_id);
            }
        }
        for session_id in positions.keys().filter(|session_id| !seen.contains(*session_id)) {
            differing += 1;
            self.notify(session_id);
        }
        debug!(differing, "compared the recordings with their summaries");
        Ok(())
    }

    /// Wait until no fold is queued or running.
    pub async fn settle(&self) {
        loop {
            let settled = self.settled.notified();
            tokio::pin!(settled);
            settled.as_mut().enable();
            if self.folding.lock().unwrap_or_else(|poison| poison.into_inner()).is_empty() {
                return;
            }
            settled.await;
        }
    }

    /// [`Self::backfill`], then [`Self::settle`]: every row matches its
    /// recording as the recordings directory is now.
    pub async fn catch_up(self: &Arc<Self>) -> anyhow::Result<()> {
        self.backfill().await?;
        self.settle().await;
        Ok(())
    }
}

/// What a fold makes of a recording.
enum Folded {
    /// The row matches the recording.
    Unchanged,
    /// The recording is gone, or its session was deleted: no row.
    Gone,
    /// The recording's new row.
    Row(Box<RecordingSummaryRecord>),
}

/// A recording's fold: the summary and the agent events of every kind in the
/// blocks folded.
#[derive(Default)]
struct Fold {
    summary: LegacySessionEventSummary,
    agent_events: usize,
}

/// The rest of a [`LegacySessionEventSummary`], beside the row's columns:
/// `recording_summaries.fold_state`.
#[derive(serde::Serialize, serde::Deserialize)]
struct FoldState {
    event_count: usize,
    agent: Option<AgentChoice>,
    workspace_path: Option<String>,
    workspace_provider: Option<String>,
    selected_model: Option<String>,
    activity: SessionActivity,
    wait: crate::inbox::WaitFold,
}

/// Fold what was appended to `session_id`'s recording since `stored`.
/// Blocking IO.
fn fold_recording(
    recordings_dir: &Path,
    session_id: &str,
    stored: Option<RecordingSummaryRecord>,
) -> Folded {
    // A deleted session's recording is not a session (NI-OD6).
    if crate::session_deletion::recording_marked_deleted(recordings_dir, session_id) {
        return Folded::Gone;
    }
    let path = ahr_events::events_ahr_path(recordings_dir, session_id);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Folded::Gone,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Folded::Gone,
        Err(error) => {
            // Not proof that the recording is gone (an unmounted volume, a
            // permission error): keep the row and let the next change or
            // backfill try again.
            warn!(
                session_id = %session_id,
                path = %path.display(),
                error = %error,
                "statting a recording to keep its summary failed"
            );
            return Folded::Unchanged;
        }
    };
    let modified_ms = modified_ms(&metadata);
    let stored = stored.filter(|row| row.fold_version == FOLD_VERSION);
    if let Some(row) = &stored {
        let unchanged = ahr_events::file_identity_key(&path)
            .is_ok_and(|identity| identity == row.file_identity)
            && i64::try_from(metadata.len()).is_ok_and(|len| len == row.recording_len)
            && modified_ms == row.recording_modified_ms;
        if unchanged {
            return Folded::Unchanged;
        }
    }
    let resumed = stored.as_ref().and_then(|row| Some((position_of(row)?, fold_of(row)?)));
    let (mut tail, mut fold) = match resumed {
        Some((position, fold)) => (SessionEventsTail::resume(path.clone(), &position), fold),
        None => (SessionEventsTail::new(path.clone()), Fold::default()),
    };
    let read = tail.read_new_blocks(|block| match block {
        TailBlock::Restart => fold = Fold::default(),
        TailBlock::Block(block_events) => {
            fold.agent_events +=
                ahr_events::visit_block_session_info_events(&path, block_events, |event| {
                    fold.summary.observe(&event)
                });
        }
    });
    tail.release_file();
    if let Err(error) = read {
        if !tail.is_stalled() {
            // Not the recording's contents (it could not be opened or read
            // now): the next change or backfill tries again.
            warn!(
                session_id = %session_id,
                path = %path.display(),
                error = %error,
                "reading a recording to keep its summary failed"
            );
            return Folded::Unchanged;
        }
    }
    if tail.is_stalled() {
        debug!(
            session_id = %session_id,
            path = %path.display(),
            "a recording has a block that cannot be decoded; its summary is not listed"
        );
    }
    match tail.position() {
        Some(position) => Folded::Row(Box::new(row_of(session_id, &fold, &position, modified_ms))),
        // Gone during the read.
        None => Folded::Gone,
    }
}

/// The recording summary [`Fold`] makes a row of.
fn row_of(
    session_id: &str,
    fold: &Fold,
    position: &TailPosition,
    modified_ms: i64,
) -> RecordingSummaryRecord {
    let summary = &fold.summary;
    let state = FoldState {
        event_count: summary.event_count,
        agent: summary.agent.clone(),
        workspace_path: summary.workspace_path.clone(),
        workspace_provider: summary.workspace_provider.clone(),
        selected_model: summary.selected_model.clone(),
        activity: summary.activity.clone(),
        wait: summary.wait.clone(),
    };
    RecordingSummaryRecord {
        session_id: session_id.to_string(),
        fold_version: FOLD_VERSION,
        file_identity: position.file_identity.clone(),
        head_bytes: position.head.clone(),
        boundary_bytes: position.boundary.clone(),
        folded_offset: i64::try_from(position.offset).unwrap_or(i64::MAX),
        stalled: position.stalled,
        recording_len: i64::try_from(position.len).unwrap_or(i64::MAX),
        recording_modified_ms: modified_ms,
        agent_event_count: i64::try_from(fold.agent_events).unwrap_or(i64::MAX),
        status: summary.status.as_ref().and_then(status_text),
        status_at: summary.status_at.map(time_text),
        started_at: summary.started_at.map(time_text),
        latest_event_at: summary.latest_event_at.map(time_text),
        task_prompt: summary.task_prompt.clone(),
        first_prompt_title: summary.first_prompt_title.clone(),
        // A fold state always serializes; an empty one would only make the
        // next fold start again from the recording's start.
        fold_state: serde_json::to_string(&state).unwrap_or_default(),
    }
}

/// The fold a row holds; `None` when it does not parse (the recording is
/// then folded again from its start).
fn fold_of(row: &RecordingSummaryRecord) -> Option<Fold> {
    let state: FoldState = serde_json::from_str(&row.fold_state).ok()?;
    let summary = LegacySessionEventSummary {
        event_count: state.event_count,
        started_at: parse_time(row.started_at.as_deref())?,
        latest_event_at: parse_time(row.latest_event_at.as_deref())?,
        status: match row.status.as_deref() {
            Some(status) => Some(parse_status(status)?),
            None => None,
        },
        status_at: parse_time(row.status_at.as_deref())?,
        agent: state.agent,
        task_prompt: row.task_prompt.clone(),
        workspace_path: state.workspace_path,
        workspace_provider: state.workspace_provider,
        activity: state.activity,
        first_prompt_title: row.first_prompt_title.clone(),
        selected_model: state.selected_model,
        wait: state.wait,
    };
    Some(Fold {
        summary,
        agent_events: usize::try_from(row.agent_event_count).ok()?,
    })
}

/// Where a row's fold stopped.
fn position_of(row: &RecordingSummaryRecord) -> Option<TailPosition> {
    Some(TailPosition {
        file_identity: row.file_identity.clone(),
        head: row.head_bytes.clone(),
        boundary: row.boundary_bytes.clone(),
        offset: u64::try_from(row.folded_offset).ok()?,
        stalled: row.stalled,
        len: u64::try_from(row.recording_len).ok()?,
    })
}

/// The summary the session list shows of a listable row
/// ([`RecordingSummaryRecord::is_listable`]): its fold, counting the agent
/// events of every kind, as decoding the whole recording does.
fn listed_summary_of(row: &RecordingSummaryRecord) -> Option<LegacySessionEventSummary> {
    // A row of an older `FOLD_VERSION` is listed as it is until the backfill
    // refolds it; dropping it would make recording-only sessions vanish from
    // the list for the minutes that takes.
    if !row.is_listable() {
        return None;
    }
    let fold = fold_of(row)?;
    let mut summary = fold.summary;
    summary.event_count = fold.agent_events;
    Some(summary)
}

fn status_text(status: &SessionStatus) -> Option<String> {
    match serde_json::to_value(status).ok()? {
        serde_json::Value::String(status) => Some(status),
        _ => None,
    }
}

fn parse_status(status: &str) -> Option<SessionStatus> {
    serde_json::from_value(serde_json::Value::String(status.to_string())).ok()
}

fn time_text(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// `Some(None)` for no time, `None` for text that is no time.
#[allow(clippy::option_option)]
fn parse_time(time: Option<&str>) -> Option<Option<DateTime<Utc>>> {
    match time {
        None => Some(None),
        Some(time) => DateTime::parse_from_rfc3339(time)
            .ok()
            .map(|time| Some(time.with_timezone(&Utc))),
    }
}

/// The metadata of the regular file at `path`, without following a symlink;
/// `None` when there is none.
fn regular_file_metadata(path: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(path).ok().filter(std::fs::Metadata::is_file)
}

fn modified_ms(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|age| i64::try_from(age.as_millis()).ok())
        .unwrap_or(0)
}

/// A recording the backfill compares with its row.
struct Recording {
    session_id: String,
    /// Whether its session was deleted (its directory carries the marker).
    deleted: bool,
    identity: Option<String>,
    len: i64,
    modified_ms: i64,
}

/// Every recording in `recordings_dir`: one listing and a `stat` per
/// recording; none is opened. Blocking IO.
fn recordings_in(recordings_dir: &Path) -> std::io::Result<Vec<Recording>> {
    let entries = match std::fs::read_dir(recordings_dir) {
        Ok(entries) => entries,
        // No recordings yet.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        // An unlistable directory is not an empty one: the backfill would
        // take every row for a deleted recording's.
        Err(error) => return Err(error),
    };
    Ok(entries
        .flatten()
        // Follows a symlinked session directory, as listing recordings always did.
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|session_id| ahr_events::is_safe_session_id_component(session_id))
        .filter_map(|session_id| {
            let path = ahr_events::events_ahr_path(recordings_dir, &session_id);
            let metadata = regular_file_metadata(&path)?;
            Some(Recording {
                deleted: crate::session_deletion::recording_marked_deleted(
                    recordings_dir,
                    &session_id,
                ),
                identity: ahr_events::file_identity_key(&path).ok(),
                len: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
                modified_ms: modified_ms(&metadata),
                session_id,
            })
        })
        .collect())
}

/// Wait until every recording summary of `state`'s server matches its
/// recording as the recordings directory is now
/// ([`RecordingSummaryMaintainer::catch_up`]); at once on a server that keeps
/// none. For tests, and for a caller that wrote recordings outside the
/// server's writer registry.
pub async fn catch_up(state: &AppState) -> anyhow::Result<()> {
    match state
        .ahr_event_writers
        .as_ref()
        .and_then(|registry| registry.recording_summaries())
    {
        Some(maintainer) => maintainer.catch_up().await,
        None => Ok(()),
    }
}

/// Remove the recording summary of `session_id`, whose recording was just
/// marked deleted, so that neither the list nor the inbox shows it. A fold
/// that read the recording before the marker was written either wrote its
/// row before this removal or finds the marker before writing
/// ([`RecordingSummaryMaintainer::row_writes`]). Best-effort: a failure is
/// logged, and the fold this queues removes the row.
pub(crate) async fn forget(state: &AppState, session_id: &str) {
    let Some(maintainer) = state
        .ahr_event_writers
        .as_ref()
        .and_then(|registry| registry.recording_summaries())
    else {
        return;
    };
    let removed = {
        let _row_writes = maintainer.row_writes.lock().await;
        RecordingSummaries::delete(&maintainer.pool, session_id).await
    };
    if let Err(error) = removed {
        warn!(
            session_id = %session_id,
            "removing a deleted session's recording summary failed: {error:#}"
        );
    }
    maintainer.notify(session_id);
}

/// The summaries the session list shows of the recordings of `session_ids`
/// that have a listable row, read from their rows alone.
pub(crate) async fn listed_summaries(
    state: &AppState,
    session_ids: &[String],
) -> HashMap<String, LegacySessionEventSummary> {
    if session_ids.is_empty() {
        return HashMap::new();
    }
    match RecordingSummaries::listable(state.db.pool(), session_ids).await {
        Ok(rows) => rows
            .iter()
            .filter_map(|row| Some((row.session_id.clone(), listed_summary_of(row)?)))
            .collect(),
        Err(error) => {
            warn!("reading the recording summaries failed: {error:#}");
            HashMap::new()
        }
    }
}

/// The sessions with a listable recording summary, newest recording first:
/// those whose recording was modified at or after `modified_since` when it
/// is given, at most `limit` when it is given.
pub(crate) async fn listable_session_ids(
    state: &AppState,
    modified_since: Option<SystemTime>,
    limit: Option<usize>,
) -> Vec<String> {
    let since_ms = modified_since.map(|since| {
        since
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .and_then(|age| i64::try_from(age.as_millis()).ok())
            .unwrap_or(0)
    });
    match RecordingSummaries::listable_ids(state.db.pool(), since_ms, limit).await {
        Ok(ids) => ids,
        Err(error) => {
            warn!("listing the recording summaries failed: {error:#}");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position() -> TailPosition {
        TailPosition {
            file_identity: "identity".to_string(),
            head: vec![0; 16],
            boundary: vec![0; 16],
            offset: 16,
            stalled: false,
            len: 16,
        }
    }

    /// A row of an older `FOLD_VERSION` is listed until the backfill refolds
    /// it; dropping it made recording-only sessions vanish from the list
    /// after every version bump.
    #[test]
    fn a_row_of_an_older_fold_version_is_still_listed() {
        let fold = Fold {
            agent_events: 3,
            ..Fold::default()
        };
        let mut row = row_of("sess", &fold, &position(), 0);
        row.fold_version = FOLD_VERSION - 1;
        let summary = listed_summary_of(&row).expect("an older row is listed as it is");
        assert_eq!(summary.event_count, 3);
    }

    /// The fold state's JSON is stored. A field added to [`FoldState`]
    /// without bumping [`FOLD_VERSION`] makes every stored row unparsable
    /// and the backfill (which compares versions, not states) never repairs
    /// them: change this literal and `FOLD_VERSION` together.
    #[test]
    fn the_stored_fold_state_shape_is_pinned_to_the_fold_version() {
        assert_eq!(FOLD_VERSION, 1, "bump together with the literal below");
        let row = row_of("sess", &Fold::default(), &position(), 0);
        let state: serde_json::Value = serde_json::from_str(&row.fold_state).unwrap();
        let mut keys: Vec<_> = state.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "activity",
                "agent",
                "event_count",
                "selected_model",
                "wait",
                "workspace_path",
                "workspace_provider"
            ]
        );
    }

    /// A directory that cannot be listed is not an empty one: the backfill
    /// would take every row for a deleted recording's and drop it.
    #[cfg(unix)]
    #[test]
    fn an_unlistable_recordings_directory_is_an_error_not_an_empty_listing() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("recordings");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unlistable = std::fs::read_dir(&dir).is_err(); // false when run as root
        let listing = recordings_in(&dir);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        if unlistable {
            assert!(
                listing.is_err(),
                "an unlistable directory must not read as empty"
            );
        }
        assert!(recordings_in(&tmp.path().join("missing")).unwrap().is_empty());
    }

    /// Only a missing recording is gone: a `stat` that fails otherwise (an
    /// unmounted volume, a permission error) keeps the row.
    #[cfg(unix)]
    #[test]
    fn a_recording_that_cannot_be_statted_is_not_gone() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let session = tmp.path().join("sess");
        std::fs::create_dir(&session).unwrap();
        std::fs::write(session.join("events.ahr"), b"x").unwrap();
        std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o000)).unwrap();
        let blocked = std::fs::symlink_metadata(session.join("events.ahr")).is_err();
        let blocked_fold = fold_recording(tmp.path(), "sess", None);
        std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o700)).unwrap();
        if blocked {
            assert!(matches!(blocked_fold, Folded::Unchanged));
        }
        std::fs::remove_file(session.join("events.ahr")).unwrap();
        assert!(matches!(
            fold_recording(tmp.path(), "sess", None),
            Folded::Gone
        ));
    }
}
