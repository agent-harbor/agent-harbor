// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The startup facts' watcher (Hub Hot-Path Performance HHP-M3;
//! `specs/REST-Service/API.md` § Hot-path performance architecture).
//!
//! The roster's seed reads its sessions' wait rows once, for a restart's
//! reconnect batch ([`crate::wait_state::take_startup_facts`]). A write this
//! process makes keeps those facts current (its hook drops the fact, the
//! commit installs the new row). A write by another connection (another
//! process on the same SQLite file, or a migration or backfill tool) reaches
//! no hook, which is why the facts used to end after
//! [`crate::wait_state::STARTUP_FACTS_WINDOW`].
//!
//! This watcher sees those writes instead, so the wait facts need no time
//! bound while it runs. It holds one read-only connection to the database
//! file, outside both pools (it takes no pool connection, and
//! `PRAGMA data_version` is per connection). Every [`WATCH_INTERVAL`] it
//! reads `data_version`, which moves when any other connection commits,
//! this process's pool connections included. When it moves, the watcher
//! reads the facts' rows, without their folds
//! ([`ah_local_db::SessionWaitStateStore::get_many_projected`]), and drops
//! every fact the table contradicts
//! ([`crate::wait_state::facts_watch_compare`], which also says why the
//! race with an install is safe). The facts' read happens after the watcher
//! starts, and the watcher compares every fact once after that read, so a
//! write between the two is not missed. Until that first full compare the
//! window still bounds the facts; after it they have no time bound.
//!
//! When the watcher cannot open its connection, or a read fails, every
//! wait fact ends at once, counted
//! (`ah_hub_wait_facts_dropped_total{reason="watcher_failed"}`), and the
//! cards read their rows. On PostgreSQL, and on a database with no file,
//! no watcher runs and the facts end at the window as before. The watcher
//! holds only a `Weak` of the database, and ends when the database is
//! dropped or its facts are taken again. While one runs,
//! `ah_hub_wait_facts_watched` counts it, so a dashboard shows whether the
//! facts are watched or bounded.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use ah_local_db::{Database, DatabaseBackend, SessionWaitStateRecord, SessionWaitStateStore};

/// How often the watcher reads `PRAGMA data_version`: the longest a fact
/// another process contradicts is answered.
pub(crate) const WATCH_INTERVAL: Duration = Duration::from_millis(250);

/// The watchers' completed ticks, over every database: the tests wait for
/// ticks, not for time, so a loaded host cannot make them miss one.
static TICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn ticked() {
    TICKS.fetch_add(1, std::sync::atomic::Ordering::Release);
}

/// How many ticks the watchers completed so far (each tick read
/// `data_version`, and compared whatever it was due to).
#[cfg(test)]
pub(crate) fn ticks() -> u64 {
    TICKS.load(std::sync::atomic::Ordering::Acquire)
}

/// The databases whose watcher runs, by scope (their `Database`'s
/// address): the watcher's number and the database it watches. A scope can
/// be reused by a new `Database` at the same address once the old one is
/// dropped (tests open many), before its watcher noticed: the number tells
/// the watchers apart.
type Running = HashMap<usize, (u64, Weak<Database>)>;

static RUNNING: std::sync::LazyLock<std::sync::Mutex<Running>> =
    std::sync::LazyLock::new(Default::default);

static WATCHERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn running() -> std::sync::MutexGuard<'static, Running> {
    RUNNING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether watcher `id` is still the one registered for `scope`.
fn is_current(scope: usize, id: u64) -> bool {
    running().get(&scope).is_some_and(|(current, _)| *current == id)
}

/// Unregister watcher `id` of `scope`, if it still is the registered one,
/// and say whether it was.
fn unregister(scope: usize, id: u64) -> bool {
    let mut running = running();
    if running.get(&scope).is_some_and(|(current, _)| *current == id) {
        running.remove(&scope);
        true
    } else {
        false
    }
}

/// Start the watcher of `state`'s database (`scope`), once: a running
/// watcher takes each new take of the startup facts on its next tick. Does
/// nothing on PostgreSQL or on a database with no file: there the facts end
/// at their window and no ended card is cached.
pub(crate) fn start(state: &crate::state::AppState, scope: usize) {
    if state.db.backend() != DatabaseBackend::Sqlite {
        return;
    }
    let Some(url) = read_only_url(&state.db.pool().connect_options().database_url) else {
        return;
    };
    start_at(state, scope, url);
}

/// [`start`] on the read-only `url` (tests pass one that cannot open). The
/// watcher's task, or `None` when one already watches the database.
pub(crate) fn start_at(
    state: &crate::state::AppState,
    scope: usize,
    url: String,
) -> Option<tokio::task::JoinHandle<()>> {
    let id = {
        let mut running = running();
        let alive = running
            .get(&scope)
            .is_some_and(|(_, db)| db.upgrade().is_some_and(|db| Arc::ptr_eq(&db, &state.db)));
        if alive {
            return None;
        }
        let id = WATCHERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        running.insert(scope, (id, Arc::downgrade(&state.db)));
        id
    };
    Some(tokio::spawn(run(Arc::downgrade(&state.db), url, scope, id)))
}

/// The URL of the database's file, opened read-only; `None` for an
/// in-memory database.
pub(crate) fn read_only_url(url: &url::Url) -> Option<String> {
    let text = url.as_str();
    if text.contains(":memory:")
        || url.query_pairs().any(|(key, value)| key == "mode" && value == "memory")
    {
        return None;
    }
    let mut url = url.clone();
    let pairs = url
        .query_pairs()
        .filter(|(key, _)| key != "mode")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect::<Vec<_>>();
    url.query_pairs_mut().clear().extend_pairs(pairs).append_pair("mode", "ro");
    Some(url.to_string())
}

/// Counts the running watchers on the gauge while it lives.
struct Watched;

impl Watched {
    fn new() -> Self {
        ah_hub_metrics::hub().wait_facts_watched.with(&[]).inc();
        Self
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        ah_hub_metrics::hub().wait_facts_watched.with(&[]).dec();
    }
}

/// What the watcher knows of one take of the startup facts.
struct FactsTake {
    generation: u64,
    /// Whether every fact was compared once after the facts' read.
    compared_filled: bool,
    /// Each row as the watcher last read it.
    last_seen: HashMap<String, Option<SessionWaitStateRecord>>,
    /// Counts this take on the gauge while its facts are watched.
    watched: Option<Watched>,
}

/// The watcher failed: the current facts end now, nothing is cached any
/// more, and the database is no longer watched (a later take of the facts
/// starts a new watcher).
fn failed(scope: usize, id: u64, what: &str, error: &dyn std::fmt::Display) {
    if !is_current(scope, id) {
        return;
    }
    tracing::warn!(
        "the database watcher could not {what}; the wait facts end now and no ended card is cached: {error:#}"
    );
    if let Some((generation, _, _)) = crate::wait_state::facts_watch_current(scope) {
        crate::wait_state::facts_watch_failed(scope, generation);
    }
    crate::ended_cards::set_watched(scope, false);
}

async fn run(db: Weak<Database>, url: String, scope: usize, id: u64) {
    // Its statements are not logged: a poll every WATCH_INTERVAL would fill
    // the statement log (and keep a server whose tests wait for a quiet log
    // from ever being quiet).
    let options = match <sqlx::any::AnyConnectOptions as std::str::FromStr>::from_str(&url) {
        Ok(options) => sqlx::ConnectOptions::disable_statement_logging(options),
        Err(error) => {
            failed(scope, id, "parse the database URL", &error);
            unregister(scope, id);
            return;
        }
    };
    // SDS3: `daemon.sqlite` may be encrypted under the daemon key (Linux
    // release builds since 2026-11-30). The watcher's own connection is keyed
    // as every opener's is (`ah_local_db::daemon_db_key::key_for_open_async`:
    // the key this process holds or loads for the file, none for a plaintext
    // one); unkeyed, its first read failed with "file is not a database" and
    // the wait facts ended at once.
    let key = match ah_local_db::connection::sqlite_file_of_url(&url) {
        Some(path) => match ah_local_db::daemon_db_key::key_for_open_async(&path).await {
            Ok(key) => key,
            Err(error) => {
                failed(scope, id, "load the daemon key", &error);
                unregister(scope, id);
                return;
            }
        },
        None => None,
    };
    let connection = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .acquire_timeout(Duration::from_secs(5))
        .after_connect(move |conn, _meta| {
            let key = key.clone();
            Box::pin(async move {
                // `PRAGMA key` must be the first statement on the file.
                if let Some(key) = &key {
                    ah_local_db::sqlcipher::key_daemon_connection(conn, key).await?;
                }
                Ok(())
            })
        })
        .connect_with(options)
        .await;
    let connection = match connection {
        Ok(connection) => connection,
        Err(error) => {
            failed(scope, id, "open the database read-only", &error);
            unregister(scope, id);
            return;
        }
    };
    if !is_current(scope, id) {
        connection.close().await;
        return;
    }
    // Whatever a dropped database at the same address left is cleared.
    crate::ended_cards::set_watched(scope, false);
    crate::ended_cards::set_watched(scope, true);
    let mut take: Option<FactsTake> = None;
    let mut data_version = None;
    let mut first = true;
    loop {
        if !std::mem::take(&mut first) {
            tokio::time::sleep(WATCH_INTERVAL).await;
        }
        if db.strong_count() == 0 || !is_current(scope, id) {
            break;
        }
        let version = match sqlx::query_scalar::<_, i64>("PRAGMA data_version")
            .fetch_one(&connection)
            .await
        {
            Ok(version) => version,
            Err(error) => {
                failed(scope, id, "read data_version", &error);
                break;
            }
        };
        let moved = data_version != Some(version);
        // The current take of the facts: a new one starts over.
        let current = crate::wait_state::facts_watch_current(scope);
        match (&current, &take) {
            (Some((generation, _, _)), Some(known)) if known.generation == *generation => {}
            (Some((generation, _, _)), _) => {
                take = Some(FactsTake {
                    generation: *generation,
                    compared_filled: false,
                    last_seen: HashMap::new(),
                    watched: None,
                });
            }
            (None, _) => take = None,
        }
        // Every fact once after the facts' read, then whenever another
        // connection committed.
        let facts_due = match (&current, &take) {
            (Some((_, _, filled)), Some(known)) => moved || (*filled && !known.compared_filled),
            _ => false,
        };
        let ended_ids = crate::ended_cards::ids_due(scope, moved);
        if !facts_due && ended_ids.is_empty() {
            data_version = Some(version);
            ticked();
            continue;
        }
        let started = Instant::now();
        if let (true, Some((generation, ids, filled)), Some(known)) =
            (facts_due, &current, take.as_mut())
        {
            let stored = match SessionWaitStateStore::get_many_projected(&connection, ids).await {
                Ok(stored) => stored,
                Err(error) => {
                    failed(scope, id, "read the wait rows", &error);
                    break;
                }
            };
            let dropped = crate::wait_state::facts_watch_compare(
                scope,
                *generation,
                &stored,
                &mut known.last_seen,
            );
            if dropped > 0 {
                tracing::debug!(
                    dropped,
                    "startup wait facts another connection contradicted"
                );
            }
            // Once every fact was compared after the facts' read, the facts
            // need no time bound: from now on any write is compared.
            if *filled && !known.compared_filled {
                known.compared_filled = true;
                if crate::wait_state::facts_watch_trusted(scope, *generation) {
                    known.watched = Some(Watched::new());
                }
            }
        }
        if !ended_ids.is_empty() {
            let stored = match SessionWaitStateStore::card_marks(&connection, &ended_ids).await {
                Ok(stored) => stored,
                Err(error) => {
                    failed(scope, id, "read the ended cards' rows", &error);
                    break;
                }
            };
            let dropped = crate::ended_cards::compare(scope, &ended_ids, &stored);
            if dropped > 0 {
                tracing::debug!(
                    dropped,
                    "cached ended cards another connection contradicted"
                );
            }
        }
        // Only after the reads: a failed tick reads again on the next one.
        data_version = Some(version);
        ticked();
        ah_hub_metrics::hub()
            .wait_facts_watch_tick_seconds
            .with(&[])
            .observe_duration(started.elapsed());
    }
    drop(take);
    if unregister(scope, id) {
        crate::ended_cards::set_watched(scope, false);
    }
    connection.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_is_opened_read_only_and_memory_is_not_watched() {
        let file = url::Url::parse("sqlite:///var/lib/hub/daemon.sqlite?mode=rwc").expect("url");
        let read_only = read_only_url(&file).expect("a file");
        assert!(read_only.ends_with("?mode=ro"), "{read_only}");
        assert!(read_only_url(&url::Url::parse("sqlite::memory:").expect("url")).is_none());
        assert!(
            read_only_url(&url::Url::parse("sqlite://hub?mode=memory&cache=shared").expect("url"))
                .is_none()
        );
    }
}
