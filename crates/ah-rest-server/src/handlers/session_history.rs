// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's history as the server loads it: the events of its store and
//! its recording, the history-load counters (`ah_hub_history_loads_total`),
//! and the recording's path. A child module of `handlers::sessions`, which
//! re-exports every item, so each keeps its path.

use super::*;

/// `caller` names the reader on `ah_hub_history_loads_total` ([`count_history_load`]).
pub(crate) async fn load_session_events(
    state: &AppState,
    session_id: &str,
    caller: &'static str,
) -> Vec<SessionEvent> {
    load_session_events_with_ahr(state, session_id, caller).await.events
}

/// Load merged SQL/cache and AHR histories for a task projection page.
///
/// Store failures are returned to the caller: lifecycle projections must fail
/// closed instead of presenting stale persisted `running` rows. Individual AHR
/// recording failures are logged and isolated because persisted session state
/// and valid sibling recordings can still produce a useful task list. AHR reads
/// are grouped in one blocking job so a large task page cannot block Tokio
/// workers once per session.
pub(crate) async fn load_session_events_batch(
    state: &AppState,
    session_ids: &[String],
) -> ServerResult<HashMap<String, Vec<SessionEvent>>> {
    let store_events =
        state
            .session_store
            .get_session_events_batch(session_ids)
            .await
            .map_err(|error| {
                ServerError::Internal(format!("failed to load task session events: {error}"))
            })?;
    let state = state.clone();
    let session_ids = session_ids.to_vec();
    let recorders = recorder_processes().await;
    // As in [`load_ahr_session_events`]: the decodes stop once this page's
    // load is no longer awaited.
    let awaited = AwaitedLoad::default();
    let still_awaited = awaited.flag();
    let ahr_events = tokio::task::spawn_blocking(move || -> ServerResult<_> {
        let mut events_by_session = HashMap::with_capacity(session_ids.len());
        for session_id in session_ids {
            if !ahr_events::is_safe_session_id_component(&session_id) {
                return Err(ServerError::Internal(format!(
                    "refusing to replay an unsafe session id in task projection: {session_id:?}"
                )));
            }
            let events = match select_ahr_events_path(
                recorders.out_file(&session_id),
                state.config.recordings_dir.as_deref(),
                &session_id,
            ) {
                Some(path) => match load_ahr_session_events_from_path(&path, &session_id, || {
                    still_awaited.load(std::sync::atomic::Ordering::Relaxed)
                }) {
                    Ok(events) => events,
                    Err(error) => {
                        warn!(
                            session_id = %session_id,
                            path = %path.display(),
                            error = %error,
                            "ignoring unreadable AHR recording while building task projection"
                        );
                        Vec::new()
                    }
                },
                None => Vec::new(),
            };
            events_by_session.insert(session_id, events);
        }
        Ok(events_by_session)
    })
    .await
    .map_err(|error| {
        ServerError::Internal(format!("failed to replay task recordings: {error}"))
    })??;

    Ok(session_ids_from_event_maps(&store_events, &ahr_events)
        .into_iter()
        .map(|session_id| {
            let events = merge_session_event_sources(
                store_events.get(&session_id).cloned().unwrap_or_default(),
                ahr_events.get(&session_id).cloned().unwrap_or_default(),
            );
            (session_id, events)
        })
        .collect())
}

fn session_ids_from_event_maps(
    left: &HashMap<String, Vec<SessionEvent>>,
    right: &HashMap<String, Vec<SessionEvent>>,
) -> HashSet<String> {
    left.keys().chain(right.keys()).cloned().collect()
}

pub(crate) async fn load_session_events_with_ahr(
    state: &AppState,
    session_id: &str,
    caller: &'static str,
) -> LoadedSessionEvents {
    load_session_events_from(
        state.session_store.as_ref(),
        state.config.recordings_dir.as_deref(),
        session_id,
        caller,
    )
    .await
}

/// A session's events from both of its sources, the store's (SQL and cache)
/// and its AHR recording, merged in time order: what every reader of a
/// session's history sees.
async fn load_session_events_from(
    store: &dyn crate::models::SessionStore,
    recordings_dir: Option<&FsPath>,
    session_id: &str,
    caller: &'static str,
) -> LoadedSessionEvents {
    count_history_load("session_events", caller, session_id);
    let sql_events = store.get_session_events(session_id).await.unwrap_or_default();
    let loaded_ahr = load_ahr_session_events(recordings_dir, session_id).await;
    let ahr_events = loaded_ahr.events;
    let ahr_event_count = ahr_events.len();
    count_history_load_events(sql_events.len() + ahr_event_count);
    LoadedSessionEvents {
        store_event_count: sql_events.len(),
        events: merge_session_event_sources(sql_events, ahr_events),
        ahr_event_count,
        ahr_events_path: loaded_ahr.path,
    }
}

/// How many times this process read a session's whole history
/// ([`load_session_events_from`], and the wait-state backfill's replay,
/// [`crate::wait_state::rebuild_row`]). A test of a read path that must read
/// no history (the inbox after a restart, milestone M16) compares it before
/// and after.
static HISTORY_LOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`HISTORY_LOADS`] so far.
pub fn history_loads() -> u64 {
    HISTORY_LOADS.load(std::sync::atomic::Ordering::SeqCst)
}

/// [`HISTORY_LOADS`] per session (tests only): a test that asserts one
/// session's history was not read is not disturbed by tests running beside it.
#[cfg(test)]
static HISTORY_LOADS_BY_SESSION: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(Default::default);

/// How many times `session_id`'s whole history was read so far (tests only).
#[cfg(test)]
pub(crate) fn history_loads_of(session_id: &str) -> u64 {
    HISTORY_LOADS_BY_SESSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
        .copied()
        .unwrap_or(0)
}

/// Whole-history reads by session, decoded into one list
/// ([`load_session_history`]; tests only: the W1 guard).
#[cfg(test)]
static WHOLE_HISTORY_READS_BY_SESSION: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, u64>>,
> = std::sync::LazyLock::new(Default::default);

/// How many times `session_id`'s whole history was decoded into one list
/// ([`load_session_history`]) so far (tests only: the W1 guard).
#[cfg(test)]
pub(crate) fn whole_history_reads_of(session_id: &str) -> u64 {
    WHOLE_HISTORY_READS_BY_SESSION
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(session_id)
        .copied()
        .unwrap_or(0)
}

/// Count one read of `session_id`'s whole history ([`HISTORY_LOADS`]), and
/// export it as `ah_hub_history_loads_total{source, caller}` (HHP audit X1).
/// `source` names what was read (`session_events`, `wait_state`), `caller`
/// the call site that read it (production 0.6.18 HF-warmth: a rate no
/// request route explained could not be told apart by source alone).
pub(crate) fn count_history_load(source: &'static str, caller: &'static str, session_id: &str) {
    HISTORY_LOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    ah_hub_metrics::hub().history_loads_total.with(&[source, caller]).inc();
    #[cfg(test)]
    {
        *HISTORY_LOADS_BY_SESSION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(session_id.to_string())
            .or_default() += 1;
    }
    #[cfg(not(test))]
    let _ = session_id;
}

/// Count one bounded read of a session's history gap (HHP-M6: a topic's
/// catch-up from a cursor, which reads only the events its ring does not
/// hold, not the whole history), and the events it read.
pub(crate) fn count_history_gap_read(events: usize) {
    let metrics = ah_hub_metrics::hub();
    metrics.history_gap_reads_total.with(&[]).inc();
    metrics
        .history_gap_read_events_total
        .with(&[])
        .add(u64::try_from(events).unwrap_or(u64::MAX));
}

/// Count the events a whole-history read decoded
/// (`ah_hub_history_load_events_total`).
pub(crate) fn count_history_load_events(events: usize) {
    ah_hub_metrics::hub()
        .history_load_events_total
        .with(&[])
        .add(u64::try_from(events).unwrap_or(u64::MAX));
}

/// One event a reduced history keeps ([`load_session_history_reduced`]):
/// what the merge needs of it and the caller's value.
struct Reduced<T> {
    /// Its time order key ([`chronological_keys`]): its own served
    /// millisecond time, since a reduction keeps none of the events keyed by
    /// their neighbours.
    key: u64,
    /// A 64-bit hash of the whole event ([`history_replay_key`]): the
    /// merge's duplicate check.
    hash: u64,
    /// Its status, for a status event (the merge's status check).
    status: Option<SessionStatus>,
    value: T,
}

/// Whether `event` takes its time order key from the event after it in its
/// store ([`chronological_keys`]): a reduction must not keep one.
fn keyed_by_neighbour(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::BudgetCircuitBreakerTripped(_)
            | SessionEvent::BudgetOverrideApproved(_)
            | SessionEvent::SpendWarning(_)
    )
}

fn reduced<T>(event: &SessionEvent, reduce: fn(&SessionEvent) -> Option<T>) -> Option<Reduced<T>> {
    let value = reduce(event)?;
    debug_assert!(
        !keyed_by_neighbour(event),
        "a reduction kept an event keyed by its neighbour"
    );
    use std::hash::Hasher as _;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(&history_replay_key(event));
    Some(Reduced {
        key: session_event_timestamp_ms(event),
        hash: hasher.finish(),
        status: match event {
            SessionEvent::Status(status) => Some(status.status.clone()),
            _ => None,
        },
        value,
    })
}

/// A session's history reduced by `reduce` as it is read (HF-warmth-stream):
/// the values of the events `reduce` keeps, in the order
/// [`load_session_events_from`] merges the whole history, and how many
/// events were read. The recording is read a block at a time and the
/// store's events one at a time, and only the kept events' values are held:
/// memory grows with what `reduce` keeps, not with the history. The merge is
/// the whole history's ([`merge_session_event_sources`]) on the kept events:
/// its duplicate check compares whole events (by a 64-bit hash of each), and
/// the order is by each event's own time, as long as `reduce` keeps none of
/// the events ordered by their neighbours ([`keyed_by_neighbour`]). Counted
/// as one history load of `caller`.
pub(crate) async fn load_session_history_reduced<T: Send + 'static>(
    store: &dyn crate::models::SessionStore,
    recordings_dir: Option<&FsPath>,
    session_id: &str,
    caller: &'static str,
    reduce: fn(&SessionEvent) -> Option<T>,
) -> (Vec<T>, usize) {
    count_history_load("session_events", caller, session_id);
    let sql_events = store.get_session_events(session_id).await.unwrap_or_default();
    let events_path = select_ahr_events_path(
        recorder_processes().await.out_file(session_id),
        recordings_dir,
        session_id,
    );
    let owned_session_id = session_id.to_string();
    // The recording is decoded on the blocking pool, never on an async
    // worker (agent-harbor#667).
    let (values, read) = match tokio::task::spawn_blocking(move || {
        merge_reduced_sources_of(
            sql_events,
            events_path.as_deref(),
            &owned_session_id,
            reduce,
        )
    })
    .await
    {
        Ok(merged) => merged,
        Err(error) => {
            warn!(
                session_id = %session_id,
                error = %error,
                "decoding the AHR session events did not finish"
            );
            (Vec::new(), 0)
        }
    };
    count_history_load_events(read);
    (values, read)
}

/// [`load_session_history_reduced`] once the store's events are read: they
/// are reduced and dropped, the recording at `events_path` is read reduced,
/// and the two merge (blocking).
pub(crate) fn merge_reduced_sources_of<T>(
    sql_events: Vec<SessionEvent>,
    events_path: Option<&FsPath>,
    session_id: &str,
    reduce: fn(&SessionEvent) -> Option<T>,
) -> (Vec<T>, usize) {
    let sql_read = sql_events.len();
    let sql_kept: Vec<Reduced<T>> =
        sql_events.iter().filter_map(|event| reduced(event, reduce)).collect();
    drop(sql_events);
    let (ahr_kept, ahr_read) = match events_path {
        Some(path) => read_ahr_events_reduced(path, session_id, reduce),
        None => (Vec::new(), 0),
    };
    let values =
        merge_reduced_session_event_sources(sql_kept, sql_read > 0, ahr_kept, ahr_read > 0);
    (values, sql_read + ahr_read)
}

/// Read `events_path` a block at a time, keeping what `reduce` keeps of each
/// event (blocking; HF-warmth-stream).
fn read_ahr_events_reduced<T>(
    events_path: &FsPath,
    session_id: &str,
    reduce: fn(&SessionEvent) -> Option<T>,
) -> (Vec<Reduced<T>>, usize) {
    let mut kept = Vec::new();
    let mut read = 0_usize;
    match ahr_events::visit_session_events(events_path, |event| {
        read += 1;
        #[cfg(test)]
        note_reduced_read_held(1);
        if let Some(value) = reduced(&event, reduce) {
            kept.push(value);
        }
    }) {
        Ok(_) => (kept, read),
        Err(err) => {
            tracing::debug!(
                session_id = %session_id,
                path = %events_path.display(),
                error = %err,
                "failed to reconstruct AHR session events"
            );
            (Vec::new(), 0)
        }
    }
}

/// The most events of a recording one reduced read held at once (tests;
/// HF-warmth-stream): one, as the read decodes and passes each event on.
#[cfg(test)]
static REDUCED_READ_HELD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
fn note_reduced_read_held(events: usize) {
    REDUCED_READ_HELD.fetch_max(events, std::sync::atomic::Ordering::SeqCst);
}

/// The most events a reduced read held at once since the last reset (tests).
#[cfg(test)]
pub(crate) fn reduced_read_held(reset: bool) -> usize {
    if reset {
        return REDUCED_READ_HELD.swap(0, std::sync::atomic::Ordering::SeqCst);
    }
    REDUCED_READ_HELD.load(std::sync::atomic::Ordering::SeqCst)
}

/// [`merge_session_event_sources`] on reduced events: the same shortcuts
/// (one source with no events at all is the other's history as it is), the
/// same status check, the same duplicate check (by whole event) and the
/// same stable time order.
fn merge_reduced_session_event_sources<T>(
    sql: Vec<Reduced<T>>,
    sql_any: bool,
    ahr: Vec<Reduced<T>>,
    ahr_any: bool,
) -> Vec<T> {
    if !sql_any {
        return ahr.into_iter().map(|kept| kept.value).collect();
    }
    if !ahr_any {
        return sql.into_iter().map(|kept| kept.value).collect();
    }
    let mut sql_status_counts: Vec<(SessionStatus, usize)> = Vec::new();
    let mut sql_event_counts: HashMap<u64, usize> = HashMap::new();
    for kept in &sql {
        if let Some(status) = &kept.status {
            if let Some((_, count)) =
                sql_status_counts.iter_mut().find(|(candidate, _)| candidate == status)
            {
                *count += 1;
            } else {
                sql_status_counts.push((status.clone(), 1));
            }
        }
        *sql_event_counts.entry(kept.hash).or_insert(0) += 1;
    }
    let mut keyed: Vec<(u64, T)> = sql.into_iter().map(|kept| (kept.key, kept.value)).collect();
    for kept in ahr {
        if let Some(status) = &kept.status {
            if consume_status_count(&mut sql_status_counts, status) {
                continue;
            }
        }
        if let Some(count) = sql_event_counts.get_mut(&kept.hash) {
            if *count > 0 {
                *count -= 1;
                continue;
            }
        }
        keyed.push((kept.key, kept.value));
    }
    keyed.sort_by_key(|(key, _)| *key);
    keyed.into_iter().map(|(_, value)| value).collect()
}

/// [`load_session_events_from`]'s events alone, for the cache-warmth
/// tracker ([`crate::cache_warmth`]), which hydrates a session from them.
pub(crate) async fn load_session_history(
    store: &dyn crate::models::SessionStore,
    recordings_dir: Option<&FsPath>,
    session_id: &str,
    caller: &'static str,
) -> Vec<SessionEvent> {
    #[cfg(test)]
    {
        *WHOLE_HISTORY_READS_BY_SESSION
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(session_id.to_string())
            .or_default() += 1;
    }
    load_session_events_from(store, recordings_dir, session_id, caller).await.events
}

#[derive(Debug, Clone, Default)]
struct LoadedAhrEvents {
    events: Vec<SessionEvent>,
    path: Option<PathBuf>,
}

/// The path of `session_id`'s events recording from the recorder table last
/// walked, never walking it (HHP-M6: the catch-up's ranged-read gate, which
/// must not wait behind a walk).
pub(crate) fn last_known_ahr_events_path(state: &AppState, session_id: &str) -> Option<PathBuf> {
    select_ahr_events_path(
        last_recorder_processes().out_file(session_id),
        state.config.recordings_dir.as_deref(),
        session_id,
    )
}

/// The path of `session_id`'s events recording (the running recorder's out
/// file, else the recordings directory's), for HHP-M4's producer history
/// reader ([`super::topic_event_stream`]).
pub(crate) async fn session_ahr_events_path(state: &AppState, session_id: &str) -> Option<PathBuf> {
    select_ahr_events_path(
        recorder_processes().await.out_file(session_id),
        state.config.recordings_dir.as_deref(),
        session_id,
    )
}

async fn load_ahr_session_events(
    recordings_dir: Option<&FsPath>,
    session_id: &str,
) -> LoadedAhrEvents {
    let Some(events_path) = select_ahr_events_path(
        recorder_processes().await.out_file(session_id),
        recordings_dir,
        session_id,
    ) else {
        return LoadedAhrEvents::default();
    };

    // Decoding a recording is blocking work proportional to its size, so it
    // runs on the blocking pool, never on an async worker (agent-harbor#667).
    // Dropping this future (a caller's timeout, an aborted task, a request
    // whose client left) does not stop a blocking task, so the decode asks
    // before each block whether this load is still awaited, and stops once it
    // is not: a timed-out daemon upload step otherwise kept decoding a 6 GB
    // recording into memory (2026-12-09).
    let awaited = AwaitedLoad::default();
    let still_awaited = awaited.flag();
    let path = events_path.clone();
    let owned_session_id = session_id.to_string();
    let events = match tokio::task::spawn_blocking(move || {
        load_ahr_session_events_from_path(&path, &owned_session_id, || {
            still_awaited.load(std::sync::atomic::Ordering::Relaxed)
        })
        .unwrap_or_default()
    })
    .await
    {
        Ok(events) => events,
        Err(error) => {
            warn!(
                session_id = %session_id,
                error = %error,
                "decoding the AHR session events did not finish"
            );
            Vec::new()
        }
    };
    LoadedAhrEvents {
        events,
        path: Some(events_path),
    }
}

pub(super) fn select_ahr_events_path(
    live_recorder_out_file: Option<PathBuf>,
    recordings_dir: Option<&FsPath>,
    session_id: &str,
) -> Option<PathBuf> {
    live_recorder_out_file
        .or_else(|| recordings_dir.map(|dir| ahr_events::events_ahr_path(dir, session_id)))
}

/// Whether a history load is still awaited: `true` until the load's future
/// is dropped, finished or not ([`load_ahr_session_events`]).
struct AwaitedLoad(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Default for AwaitedLoad {
    fn default() -> Self {
        Self(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            true,
        )))
    }
}

impl AwaitedLoad {
    fn flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.0)
    }
}

impl Drop for AwaitedLoad {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

fn load_ahr_session_events_from_path(
    events_path: &FsPath,
    session_id: &str,
    wanted: impl Fn() -> bool,
) -> anyhow::Result<Vec<SessionEvent>> {
    match ahr_events::reconstruct_session_events_while(events_path, wanted) {
        Ok(events) => Ok(events),
        Err(err) => {
            tracing::debug!(
                session_id = %session_id,
                path = %events_path.display(),
                error = %err,
                "failed to reconstruct AHR session events"
            );
            Err(err)
        }
    }
}

#[cfg(test)]
mod abandoned_load_tests {
    use super::*;

    /// A history load whose caller gave up stops decoding: a daemon's upload
    /// step that timed out at 30 s left the decode of a 6 GB recording
    /// running on the blocking pool, into one vector, until the memory guard
    /// stopped the daemon (gpu-server-002 and arch, 2026-12-09).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn a_history_load_its_caller_dropped_stops_decoding() {
        const BLOCKS: u32 = 40;
        let temp = tempfile::TempDir::new().expect("recordings tempdir");
        let dir = temp.path().join("recordings");
        let id = "abandoned-load";
        let registry = crate::ahr_events::AhrEventWriterRegistry::new(
            dir.clone(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        for idx in 0..BLOCKS {
            registry
                .write_event(
                    id,
                    &SessionEvent::status(
                        SessionStatus::Running,
                        1_786_000_000_000 + u64::from(idx),
                    ),
                    idx,
                )
                .expect("write recording event");
            // One block per event.
            registry.flush_session(id);
        }
        let path = crate::ahr_events::events_ahr_path(&dir, id);

        // The decode pauses after its first block until the caller is gone.
        let (reached_tx, reached_rx) = std::sync::mpsc::channel::<()>();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
        let reached_tx = std::sync::Mutex::new(Some(reached_tx));
        let resume_rx = std::sync::Mutex::new(resume_rx);
        crate::ahr_events::event_block_decodes::on_block(&path, move || {
            if let Some(reached) = reached_tx.lock().expect("hook").take() {
                let _ = reached.send(());
                let _ = resume_rx.lock().expect("hook").recv();
            }
        });

        let loading = {
            let dir = dir.clone();
            tokio::spawn(async move { load_ahr_session_events(Some(&dir), id).await })
        };
        tokio::task::spawn_blocking(move || reached_rx.recv().expect("the decode started"))
            .await
            .expect("join");
        loading.abort();
        let _ = loading.await;
        resume_tx.send(()).expect("resume the decode");

        // The decoder notices at its next block, well before the last.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let decoded = crate::ahr_events::event_block_decodes::count(&path);
        assert!(
            decoded <= 2,
            "the decode went on after its caller dropped the load: {decoded} of {BLOCKS} blocks"
        );
    }
}
