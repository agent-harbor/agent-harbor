// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session lifecycle journal survives a server restart (Hub Hot-Path
//! Performance HHP-M3, audit row L9; `specs/Remote-Mode.md` §3.2).
//!
//! Before this, the journal's epoch was minted per process, so every daemon
//! following `GET /api/v1/session-lifecycle/events` resynced after any hub
//! restart: it paged the whole `GET /api/v1/sessions` list, all of them at
//! once. Now the journal is written to a file beside the server's database
//! ([`journal_path`]): its epoch, its head, its replay window, and what it
//! last published of each session still active. A starting server continues
//! it ([`restore`]):
//!
//! - the epoch is the same, so a daemon's cursor is still a position in it,
//!   and a reconnect replays what the daemon missed from the window;
//! - numbering resumes [`crate::session_lifecycle::RESTORE_GAP`] past the
//!   persisted head: a cursor naming a change the previous process made after
//!   it last persisted (it persists within [`PERSIST_INTERVAL`]) is resynced,
//!   never mistaken for a position in this process' numbering;
//! - each session it last published as active is compared with its row,
//!   which may have changed while the server was down or as it started (a
//!   start-up settles the sessions whose recorder is gone), and each
//!   difference is published, so the daemons hear of it as of any change.
//!
//! The file is written off the request path, by a task that writes it when
//! the journal changed since its last write.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionLifecycleEvent, SessionStatus};
use serde::{Deserialize, Serialize};

use crate::session_lifecycle::{JournalSnapshot, LifecycleRecord, TeamScope};
use crate::state::AppState;

/// How often the journal is written while it changes.
pub const PERSIST_INTERVAL: Duration = Duration::from_secs(1);

const FORMAT_VERSION: u32 = 1;

/// The journal's file beside the database at `database_path`, or `None` for
/// a database without a file (in memory).
pub fn journal_path(database_path: &str) -> Option<PathBuf> {
    let path = database_path.trim();
    if path.is_empty() || path == ":memory:" || path.starts_with("file::memory") {
        return None;
    }
    let mut file = PathBuf::from(path).into_os_string();
    file.push(".lifecycle-journal.json");
    Some(PathBuf::from(file))
}

/// A record's owning team as the file holds it: JSON cannot tell
/// `Option<Option<_>>`'s `None` from `Some(None)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "scope", content = "team")]
enum PersistedTeam {
    Unknown,
    Org,
    Team(String),
}

impl From<&TeamScope> for PersistedTeam {
    fn from(team: &TeamScope) -> Self {
        match team {
            None => Self::Unknown,
            Some(None) => Self::Org,
            Some(Some(team)) => Self::Team(team.clone()),
        }
    }
}

impl From<PersistedTeam> for TeamScope {
    fn from(team: PersistedTeam) -> Self {
        match team {
            PersistedTeam::Unknown => None,
            PersistedTeam::Org => Some(None),
            PersistedTeam::Team(team) => Some(Some(team)),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedRecord {
    seq: u64,
    org_id: Option<String>,
    team: PersistedTeam,
    event: SessionLifecycleEvent,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedActive {
    session_id: String,
    status: SessionStatus,
    org_id: Option<String>,
    team: PersistedTeam,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedJournal {
    version: u32,
    epoch: String,
    head: u64,
    window: Vec<PersistedRecord>,
    active: Vec<PersistedActive>,
}

fn encode(snapshot: &JournalSnapshot) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec(&PersistedJournal {
        version: FORMAT_VERSION,
        epoch: snapshot.epoch.clone(),
        head: snapshot.head,
        window: snapshot
            .window
            .iter()
            .map(|record| PersistedRecord {
                seq: record.seq,
                org_id: record.org_id.clone(),
                team: PersistedTeam::from(&record.team),
                event: record.event.clone(),
            })
            .collect(),
        active: snapshot
            .active
            .iter()
            .map(|(session_id, status, org_id, team)| PersistedActive {
                session_id: session_id.clone(),
                status: status.clone(),
                org_id: org_id.clone(),
                team: PersistedTeam::from(team),
            })
            .collect(),
    })
}

fn decode(bytes: &[u8]) -> anyhow::Result<JournalSnapshot> {
    let persisted: PersistedJournal = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        persisted.version == FORMAT_VERSION,
        "the journal file has format version {}, not {FORMAT_VERSION}",
        persisted.version
    );
    Ok(JournalSnapshot {
        epoch: persisted.epoch,
        head: persisted.head,
        window: persisted
            .window
            .into_iter()
            .map(|record| LifecycleRecord {
                seq: record.seq,
                org_id: record.org_id,
                team: record.team.into(),
                event: record.event,
            })
            .collect(),
        active: persisted
            .active
            .into_iter()
            .map(|active| {
                (
                    active.session_id,
                    active.status,
                    active.org_id,
                    active.team.into(),
                )
            })
            .collect(),
    })
}

/// Write `snapshot` to `path` atomically (a temporary file, synced, then
/// renamed over it). Blocking: call it on the blocking pool.
pub fn write(path: &Path, snapshot: &JournalSnapshot) -> anyhow::Result<()> {
    use std::io::Write as _;
    let bytes = encode(snapshot)?;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    {
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, path)?;
    Ok(())
}

/// The journal persisted at `path`, if there is a readable one. Blocking.
pub fn read(path: &Path) -> anyhow::Result<Option<JournalSnapshot>> {
    match std::fs::read(path) {
        Ok(bytes) => decode(&bytes).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Keep the journal's index of the sessions' executors (Hub Hot-Path
/// Performance L9) current from now on: the request router reports its
/// routes, and the placements open at this start are entered. When the
/// router cannot report every route (a hosted gateway's router reads them
/// from the database another process writes), the feed keeps looking up the
/// executor of a record published without one.
pub async fn index_executors(state: &AppState) {
    let Some(journal) = state.session_store.session_lifecycle() else {
        return;
    };
    let complete = match state.executor_session_router.as_ref() {
        None => true,
        Some(router) => {
            let routed = journal.clone();
            router.observe_executor_routes(Arc::new(move |session_id, executor| {
                routed.executor_routed(session_id, executor);
            }))
        }
    };
    journal.set_executors_complete(complete);
    match ah_local_db::HostedExecutorAssignmentStore::new(state.background_db.pool())
        .list_incomplete()
        .await
    {
        Ok(placements) => journal.seed_placements(
            placements
                .into_iter()
                .map(|placement| (placement.session_id, placement.executor_id)),
        ),
        Err(error) => {
            // The feed then names these sessions' executors from their next
            // placement or route, and looks them up meanwhile.
            journal.set_executors_complete(false);
            tracing::warn!(error = %format!("{error:#}"), "could not read the open executor placements");
        }
    }
}

/// Continue the journal persisted beside `state`'s database (module docs),
/// then publish what changed in the rows of the sessions it last published
/// as active. Returns how many such changes it published, or `None` when no
/// journal was restored (none persisted, an unreadable file, a journal that
/// already recorded something in this process): the feed then starts a new
/// epoch, as before.
pub async fn restore(state: &AppState) -> Option<usize> {
    let journal = state.session_store.session_lifecycle()?;
    let path = journal_path(&state.config.database_path)?;
    let read_path = path.clone();
    let snapshot = match tokio::task::spawn_blocking(move || read(&read_path)).await {
        Ok(Ok(Some(snapshot))) => snapshot,
        Ok(Ok(None)) => return None,
        Ok(Err(error)) => {
            tracing::warn!(path = %path.display(), "the session lifecycle journal could not be read; starting a new one: {error:#}");
            return None;
        }
        Err(error) => {
            tracing::warn!("reading the session lifecycle journal failed: {error}");
            return None;
        }
    };
    let persisted_head = snapshot.head;
    if !journal.restore(snapshot) {
        tracing::info!(
            "the session lifecycle journal recorded changes before it could be restored; starting a new epoch"
        );
        return None;
    }
    let changed = publish_changes_since_persisted(state, &journal).await;
    tracing::info!(
        epoch = journal.epoch(),
        persisted_head,
        changed,
        "the session lifecycle journal continues from before the restart"
    );
    Some(changed)
}

/// Compare the sessions the restored journal last published as active with
/// their rows; publish each difference (a removal for a row that is gone).
/// Only the single-user organization's rows are read
/// ([`crate::models::SessionStore::roster_rows`]); others are left as they
/// were published.
async fn publish_changes_since_persisted(
    state: &AppState,
    journal: &crate::session_lifecycle::SessionLifecycleJournal,
) -> usize {
    let active = journal
        .published_active()
        .into_iter()
        .filter(|(_, _, org_id, _)| {
            org_id.as_deref().is_none_or(|org| org == ah_local_db::DEFAULT_TENANT_ID)
        })
        .collect::<Vec<_>>();
    if active.is_empty() {
        return 0;
    }
    let ids = active.iter().map(|(session_id, ..)| session_id.clone()).collect::<Vec<_>>();
    let rows = match state.session_store.roster_rows(Some(&ids)).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                "reading the rows of the sessions active before the restart failed: {error:#}"
            );
            return 0;
        }
    };
    let mut rows = rows
        .into_iter()
        .map(|row| (row.session.id.clone(), row))
        .collect::<std::collections::HashMap<_, _>>();
    let mut changed = 0;
    for (session_id, status, org_id, team) in active {
        match rows.remove(&session_id) {
            Some(row) if row.session.status != status => {
                let team = row.team.clone().or(team);
                journal.session_updated(&row.session, Some(&status), team);
                changed += 1;
            }
            Some(_) => {}
            None => {
                journal.session_removed(&session_id, None, org_id, team);
                changed += 1;
            }
        }
    }
    changed
}

/// Write the journal of `state`'s store every [`PERSIST_INTERVAL`] while it
/// changes, for the server's life.
pub async fn run(state: AppState) {
    let Some(journal) = state.session_store.session_lifecycle() else {
        return;
    };
    let Some(path) = journal_path(&state.config.database_path) else {
        return;
    };
    let mut written = None;
    let mut interval = tokio::time::interval(PERSIST_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        let head = journal.head();
        if written == Some(head) {
            continue;
        }
        let snapshot = journal.snapshot();
        let path = path.clone();
        match tokio::task::spawn_blocking(move || write(&path, &snapshot)).await {
            Ok(Ok(())) => written = Some(head),
            Ok(Err(error)) => {
                tracing::warn!("writing the session lifecycle journal failed: {error:#}")
            }
            Err(error) => tracing::warn!("writing the session lifecycle journal failed: {error}"),
        }
    }
}

#[cfg(test)]
#[path = "session_lifecycle_persist_tests.rs"]
mod tests;
