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

/// Start the watcher of take `generation` of the startup facts of `state`'s
/// database (`scope`). Does nothing on PostgreSQL or on a database with no
/// file: those facts end at their window.
pub(crate) fn start(state: &crate::state::AppState, scope: usize, generation: u64) {
    if state.db.backend() != DatabaseBackend::Sqlite {
        return;
    }
    let Some(url) = read_only_url(&state.db.pool().connect_options().database_url) else {
        return;
    };
    tokio::spawn(run(Arc::downgrade(&state.db), url, scope, generation));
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

pub(crate) async fn run(db: Weak<Database>, url: String, scope: usize, generation: u64) {
    // Its statements are not logged: a poll every WATCH_INTERVAL would fill
    // the statement log (and keep a server whose tests wait for a quiet log
    // from ever being quiet).
    let options = match <sqlx::any::AnyConnectOptions as std::str::FromStr>::from_str(&url) {
        Ok(options) => sqlx::ConnectOptions::disable_statement_logging(options),
        Err(error) => {
            tracing::warn!(
                "the startup facts' watcher could not parse the database URL; the wait facts end now: {error:#}"
            );
            crate::wait_state::facts_watch_failed(scope, generation);
            return;
        }
    };
    let connection = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await;
    let connection = match connection {
        Ok(connection) => connection,
        Err(error) => {
            tracing::warn!(
                "the startup facts' watcher could not open the database read-only; the wait facts end now: {error:#}"
            );
            crate::wait_state::facts_watch_failed(scope, generation);
            return;
        }
    };
    let mut watched = None;
    let mut data_version = None;
    let mut compared_filled = false;
    let mut last_seen = HashMap::<String, Option<SessionWaitStateRecord>>::new();
    let mut first = true;
    loop {
        if !std::mem::take(&mut first) {
            tokio::time::sleep(WATCH_INTERVAL).await;
        }
        if db.strong_count() == 0 {
            break;
        }
        let Some((ids, filled)) = crate::wait_state::facts_watch_ids(scope, generation) else {
            break;
        };
        let version = match sqlx::query_scalar::<_, i64>("PRAGMA data_version")
            .fetch_one(&connection)
            .await
        {
            Ok(version) => version,
            Err(error) => {
                tracing::warn!(
                    "the startup facts' watcher could not read data_version; the wait facts end now: {error:#}"
                );
                crate::wait_state::facts_watch_failed(scope, generation);
                break;
            }
        };
        // Nothing committed since the last read, and every fact was
        // compared once after the facts' read: nothing to do.
        if data_version == Some(version) && (compared_filled || !filled) {
            continue;
        }
        data_version = Some(version);
        let started = Instant::now();
        let stored = match SessionWaitStateStore::get_many_projected(&connection, &ids).await {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(
                    "the startup facts' watcher could not read the rows; the wait facts end now: {error:#}"
                );
                crate::wait_state::facts_watch_failed(scope, generation);
                break;
            }
        };
        let dropped =
            crate::wait_state::facts_watch_compare(scope, generation, &stored, &mut last_seen);
        // Once every fact was compared after the facts' read, the facts
        // need no time bound: from now on any write is compared.
        if filled && !compared_filled {
            compared_filled = true;
            if !crate::wait_state::facts_watch_trusted(scope, generation) {
                break;
            }
            watched = Some(Watched::new());
        }
        ah_hub_metrics::hub()
            .wait_facts_watch_tick_seconds
            .with(&[])
            .observe_duration(started.elapsed());
        if dropped > 0 {
            tracing::debug!(
                dropped,
                "startup wait facts another connection contradicted"
            );
        }
    }
    drop(watched);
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
