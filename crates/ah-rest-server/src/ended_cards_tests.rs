// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ended-card cache (HHP-M3, (b2)), over a real SQLite file database
//! and the production card path ([`crate::wait_state::card_row_of`]), with
//! the database's watcher started as the roster's seed starts it.

use std::sync::Arc;
use std::time::Duration;

use super::*;

/// Wait for the watcher to complete `n` more ticks (at most 30 s, a bound
/// only a stuck watcher reaches), so "within one poll" is checked as "by the
/// second completed tick after the write", whatever the host's load.
async fn watcher_ticks(n: u64) {
    let start = crate::wait_facts_watch::ticks();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while crate::wait_facts_watch::ticks() < start + n {
        assert!(std::time::Instant::now() < deadline, "the watcher ticks");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;
/// What an answer from memory must come within: far below any pool wait.
const AT_ONCE: Duration = Duration::from_millis(100);

/// A hub state on a file database (its read pool apart from its main pool),
/// in `dir`, with its watcher started.
async fn watched_state(dir: &std::path::Path) -> crate::state::AppState {
    let state = unwatched_state(dir).await;
    // The seed's call: registers the wait-row hook and starts the watcher.
    crate::wait_state::take_startup_facts(&state, &[], Duration::from_secs(30)).await;
    let scope = scope_of(&state);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !watched(scope) {
        assert!(std::time::Instant::now() < deadline, "the watcher runs");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    state
}

async fn unwatched_state(dir: &std::path::Path) -> crate::state::AppState {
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

fn scope_of(state: &crate::state::AppState) -> usize {
    Arc::as_ptr(&state.db) as usize
}

/// An ended session `id` (status `completed`) with a wait row that agrees
/// with it and a stored usage fold, written as another process would.
async fn ended_session(state: &crate::state::AppState, id: &str) {
    session_row(state, id, "completed").await;
    sqlx::query(
        "INSERT INTO session_wait_state (session_id, org_id, needs_input, status, fold, \
         fold_version, origin, updated_at) VALUES (?, ?, 0, 'completed', '{}', 0, 'test', \
         '2026-11-29T00:00:00Z')",
    )
    .bind(id)
    .bind(ORG)
    .execute(state.db.pool())
    .await
    .expect("a wait row");
}

async fn session_row(state: &crate::state::AppState, id: &str, status: &str) {
    sqlx::query(
        "INSERT INTO sessions (id, org_id, status, started_at, ended_at) \
         VALUES (?, ?, ?, '2026-11-29T00:00:00.000Z', '2026-11-29T00:10:00.000Z')",
    )
    .bind(id)
    .bind(ORG)
    .bind(status)
    .execute(state.db.pool())
    .await
    .expect("a session row");
}

async fn hold(pool: &sqlx::AnyPool) -> Vec<sqlx::pool::PoolConnection<sqlx::Any>> {
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await.expect("a connection"));
    }
    held
}

/// One in-process write kind: its name, and the write of a session id.
type WriteKind = (&'static str, Box<dyn Fn(&str)>);

async fn card(
    state: &crate::state::AppState,
    id: &str,
    memo: bool,
) -> Option<Option<Arc<SessionCardRow>>> {
    crate::wait_state::card_row_of(state, ORG, id, memo).await
}

fn cached(state: &crate::state::AppState, id: &str) -> bool {
    scopes()
        .get(&scope_of(state))
        .is_some_and(|scope| scope.entries.contains_key(id))
}

/// (a) An ended card's later opens, and its stream's ticks (`memo` off),
/// read nothing: answered with both pools held. The revert check is the
/// first open, which reads (with the read pool held it waits).
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_ended_cards_later_reads_take_no_read() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let state = watched_state(tmp.path()).await;
    ended_session(&state, "ended-a").await;
    {
        let _read = hold(state.db.read_pool()).await;
        assert!(
            tokio::time::timeout(AT_ONCE, card(&state, "ended-a", false)).await.is_err(),
            "the revert check: the first read waits for the read pool"
        );
    }
    let first = card(&state, "ended-a", false).await.flatten().expect("the card");
    assert_eq!(first.status, "completed");
    assert!(cached(&state, "ended-a"), "cached once read");
    let _main = hold(state.db.pool()).await;
    let _read = hold(state.db.read_pool()).await;
    for memo in [true, false] {
        let again = tokio::time::timeout(AT_ONCE, card(&state, "ended-a", memo))
            .await
            .expect("answered from the cache, no read")
            .flatten()
            .expect("the card");
        assert_eq!(again.status, "completed");
        assert_eq!(
            again.wait.as_ref().map(|wait| wait.fold.as_str()),
            Some(""),
            "slim"
        );
    }
}

/// Only an ended row that agrees with its wait row is cached: an active
/// session's, and a drifted one's (its wait row still says `running`), are
/// read every time.
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn active_and_drifted_rows_are_not_cached() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let state = watched_state(tmp.path()).await;
    session_row(&state, "active", "running").await;
    session_row(&state, "drifted", "completed").await;
    sqlx::query(
        "INSERT INTO session_wait_state (session_id, org_id, needs_input, status, fold, \
         fold_version, origin, updated_at) VALUES ('drifted', ?, 1, 'running', '{}', 0, 'test', \
         '2026-11-29T00:00:00Z')",
    )
    .bind(ORG)
    .execute(state.db.pool())
    .await
    .expect("a drifted wait row");
    for id in ["active", "drifted"] {
        assert!(card(&state, id, false).await.flatten().is_some());
        assert!(!cached(&state, id), "{id} is not cached");
    }
}

/// (b) Each in-process write kind drops the entry, and the next read reads
/// the row again: a wait-row write (the upsert hook), a write of the
/// session row (a resume, through the roster's feed), a fold
/// (`recording_folded`), a delete, and an install of a collected write.
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn every_in_process_write_drops_the_entry() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let state = watched_state(tmp.path()).await;
    let topics = state.session_store.active_sessions().expect("the store keeps topics");
    let kinds: [WriteKind; 3] = [
        ("session row", {
            let topics = Arc::clone(&topics);
            Box::new(move |id: &str| {
                let session = crate::roster::tests::session(
                    id,
                    ah_rest_api_contract::SessionStatus::Resuming,
                );
                crate::roster::session_written(
                    &topics,
                    &session,
                    &Some(None),
                    crate::roster::ManagerWrite::Unknown,
                );
            })
        }),
        (
            "fold",
            Box::new(|id: &str| crate::roster::recording_folded(None, id, None)),
        ),
        ("delete", {
            let topics = Arc::clone(&topics);
            Box::new(move |id: &str| crate::roster::session_removed(&topics, id))
        }),
    ];
    for (n, (kind, write)) in kinds.iter().enumerate() {
        let id = format!("ended-b{n}");
        ended_session(&state, &id).await;
        card(&state, &id, false).await.flatten().expect("the card");
        assert!(cached(&state, &id), "{kind}: cached");
        write(&id);
        assert!(!cached(&state, &id), "{kind}: dropped at once");
    }
    // The wait-row write, through `upsert_in_tx` and its hook.
    ended_session(&state, "ended-b-wait").await;
    card(&state, "ended-b-wait", false).await.flatten().expect("the card");
    assert!(cached(&state, "ended-b-wait"));
    let mut record = ah_local_db::SessionWaitStateStore::get_many(
        state.db.pool(),
        &["ended-b-wait".to_string()],
    )
    .await
    .expect("read")
    .pop()
    .expect("the row");
    record.needs_input = true;
    let mut tx = state.db.pool().begin().await.expect("a transaction");
    ah_local_db::SessionWaitStateStore::upsert_in_tx(&mut tx, &record)
        .await
        .expect("the write");
    tx.commit().await.expect("commit");
    assert!(!cached(&state, "ended-b-wait"), "wait row: dropped at once");
    let reread = card(&state, "ended-b-wait", false).await.flatten().expect("the card");
    assert!(
        reread.wait.as_ref().is_some_and(|wait| wait.needs_input),
        "the row as written"
    );

    // An install of a collected write drops the card again, and never puts
    // anything in the cache: the write commits (its hook drops), the card
    // is read and cached again, then the write's install drops it.
    assert!(
        cached(&state, "ended-b-wait"),
        "cached again from the re-read"
    );
    // Collected writes are pending only while startup facts are held (the
    // seed's): take them for this session.
    crate::wait_state::take_startup_facts(
        &state,
        &["ended-b-wait".to_string()],
        Duration::from_secs(30),
    )
    .await;
    let (committed, written) = crate::wait_state::collect_writes(async {
        let mut record = ah_local_db::SessionWaitStateStore::get_many(
            state.db.pool(),
            &["ended-b-wait".to_string()],
        )
        .await
        .expect("read")
        .pop()
        .expect("the row");
        record.needs_input = false;
        let mut tx = state.db.pool().begin().await.expect("a transaction");
        ah_local_db::SessionWaitStateStore::upsert_in_tx(&mut tx, &record)
            .await
            .expect("the write");
        tx.commit().await
    })
    .await;
    committed.expect("committed");
    // Another connection writes the row again (no hook), and the card is
    // read and cached from that row before the collected write's install.
    sqlx::query("UPDATE session_wait_state SET needs_input = 1 WHERE session_id = ?")
        .bind("ended-b-wait")
        .execute(state.db.pool())
        .await
        .expect("the other write");
    let cached_row = card(&state, "ended-b-wait", false).await.flatten().expect("the card");
    assert!(cached_row.wait.as_ref().is_some_and(|wait| wait.needs_input));
    assert!(
        cached(&state, "ended-b-wait"),
        "cached again before the install"
    );
    // The install's row (needs_input false) differs from the cached one: it
    // drops the card, and never installs its own row.
    crate::wait_state::install_writes(&written);
    assert!(
        !cached(&state, "ended-b-wait"),
        "the install drops it, never installs it"
    );
}

/// An in-process write that leaves the card as it was keeps the entry,
/// counted as unchanged by its writer: the same wait row rewritten (a
/// backfill), the same usage fold rewritten (a startup refold), the same
/// ended status rewritten through the roster's feed. A changed write of each
/// drops it under its writer's reason (`write_wait_row`, `write_summary`,
/// `write_session_row`).
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_unchanged_write_keeps_the_entry() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let state = watched_state(tmp.path()).await;
    let topics = state.session_store.active_sessions().expect("the store keeps topics");
    let unchanged = |writer: &str| {
        ah_hub_metrics::hub().ended_cards_unchanged_writes_total.with(&[writer]).get()
    };
    let drops =
        |reason: &str| ah_hub_metrics::hub().ended_cards_dropped_total.with(&[reason]).get();
    ended_session(&state, "ended-same").await;
    let first = card(&state, "ended-same", false).await.flatten().expect("the card");

    // The same wait row, rewritten through upsert_in_tx (its hook).
    let before = unchanged("wait_row");
    let record =
        ah_local_db::SessionWaitStateStore::get_many(state.db.pool(), &["ended-same".to_string()])
            .await
            .expect("read")
            .pop()
            .expect("the row");
    let mut tx = state.db.pool().begin().await.expect("a transaction");
    ah_local_db::SessionWaitStateStore::upsert_in_tx(&mut tx, &record)
        .await
        .expect("the write");
    tx.commit().await.expect("commit");
    assert!(
        cached(&state, "ended-same"),
        "the same wait row keeps the card"
    );
    assert!(unchanged("wait_row") > before, "counted as unchanged");

    // The same usage fold (the card has none), and the same ended status.
    let before = unchanged("summary");
    summary_written("ended-same", false, first.usage_fold.as_deref());
    assert!(cached(&state, "ended-same"), "the same fold keeps the card");
    assert!(unchanged("summary") > before);
    let before = unchanged("session_row");
    crate::roster::session_written(
        &topics,
        &crate::roster::tests::session(
            "ended-same",
            ah_rest_api_contract::SessionStatus::Completed,
        ),
        &Some(None),
        crate::roster::ManagerWrite::Unknown,
    );
    assert!(
        cached(&state, "ended-same"),
        "the same status keeps the card"
    );
    assert!(unchanged("session_row") > before);

    // A changed write of each kind drops it under its writer's reason.
    for (reason, change) in [
        ("write_summary", 0),
        ("write_session_row", 1),
        ("write_wait_row", 2),
    ] {
        card(&state, "ended-same", false).await.flatten().expect("the card");
        assert!(cached(&state, "ended-same"), "{reason}: cached");
        let before = drops(reason);
        match change {
            0 => summary_written("ended-same", false, Some("{\"changed\":true}")),
            1 => crate::roster::session_written(
                &topics,
                &crate::roster::tests::session(
                    "ended-same",
                    ah_rest_api_contract::SessionStatus::Failed,
                ),
                &Some(None),
                crate::roster::ManagerWrite::Unknown,
            ),
            _ => {
                let mut changed = record.clone();
                changed.kind = Some("changed".to_string());
                wait_written(&changed);
            }
        }
        assert!(!cached(&state, "ended-same"), "{reason}: dropped");
        assert!(drops(reason) > before, "{reason}: counted");
    }
}

/// An ended card's launcher is read once and then kept with its entry: the
/// second lookup answers with the read pool held (a launcher never changes).
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_ended_cards_launcher_is_read_once() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let state = watched_state(tmp.path()).await;
    ended_session(&state, "ended-launcher").await;
    card(&state, "ended-launcher", false).await.flatten().expect("the card");
    assert!(cached(&state, "ended-launcher"));
    let first = crate::handlers::sessions::session_launcher_in_org(&state, ORG, "ended-launcher")
        .await
        .expect("the launcher");
    assert!(first.is_some(), "the session's row answers: {first:?}");
    let _main = hold(state.db.pool()).await;
    let _read = hold(state.db.read_pool()).await;
    let again = tokio::time::timeout(
        AT_ONCE,
        crate::handlers::sessions::session_launcher_in_org(&state, ORG, "ended-launcher"),
    )
    .await
    .expect("answered from the cached entry, no read")
    .expect("the launcher");
    assert_eq!(again, first);
}

/// (c) A raw `UPDATE sessions SET status` from another connection (the
/// writers that bypass the journal's roster feed: a resume, the
/// reconciler's interrupted marking), and a raw write of the wait row, each
/// drop the entry within one watcher poll, counted.
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn another_connections_write_drops_the_entry_within_one_poll() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let state = watched_state(tmp.path()).await;
    let other = || async {
        sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&format!(
                "sqlite:{}",
                tmp.path().join("hub.sqlite").display()
            ))
            .await
            .expect("another connection")
    };
    let statements = [
        (
            "status",
            "UPDATE sessions SET status = 'resuming' WHERE id = ?",
        ),
        (
            "ended_at",
            "UPDATE sessions SET ended_at = '2026-11-29T01:00:00.000Z' WHERE id = ?",
        ),
        (
            "wait row",
            "UPDATE session_wait_state SET kind = 'external' WHERE session_id = ?",
        ),
        (
            "wait row delete",
            "DELETE FROM session_wait_state WHERE session_id = ?",
        ),
    ];
    for (n, (what, statement)) in statements.iter().enumerate() {
        let id = format!("ended-c{n}");
        ended_session(&state, &id).await;
        card(&state, &id, false).await.flatten().expect("the card");
        assert!(cached(&state, &id), "{what}: cached");
        // Let the watcher verify the fill first, so the drop below is the
        // write's.
        watcher_ticks(2).await;
        assert!(
            cached(&state, &id),
            "{what}: still cached after the watcher's ticks"
        );
        let drops = ah_hub_metrics::hub()
            .ended_cards_dropped_total
            .with(&["other_connection"])
            .get();
        let pool = other().await;
        sqlx::query(statement).bind(&id).execute(&pool).await.expect("the other write");
        pool.close().await;
        watcher_ticks(2).await;
        assert!(
            !cached(&state, &id),
            "{what}: dropped by the second tick after the write"
        );
        assert!(
            ah_hub_metrics::hub()
                .ended_cards_dropped_total
                .with(&["other_connection"])
                .get()
                > drops,
            "{what}: counted"
        );
    }
}

/// (d) The cache keeps at most [`ENDED_CARDS_MAX`] cards per database: the
/// least recently used is evicted, counted, and the entries gauge follows.
///
/// @tag ah-rest-server
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn the_cache_is_bounded() {
    // A scope no database has: this test's own.
    let scope = usize::MAX - 7;
    set_watched(scope, true);
    let row = |id: &str| SessionCardRow {
        session_id: id.to_string(),
        status: "completed".to_string(),
        org_id: Some(ORG.to_string()),
        team_id: None,
        ended_at: None,
        wait: None,
        usage_fold: None,
    };
    let evictions = ah_hub_metrics::hub().ended_cards_dropped_total.with(&["evicted"]).get();
    for n in 0..ENDED_CARDS_MAX + 10 {
        let id = format!("bound-{n}");
        fill(scope, &row(&id), drop_generation(&id));
        if n == 0 {
            // The first stays in use: it is never the least recently used.
            assert!(lookup(scope, ORG, "bound-0").is_some());
        }
        if n % 1000 == 0 {
            assert!(lookup(scope, ORG, "bound-0").is_some());
        }
    }
    let held = scopes().get(&scope).map_or(0, |scope| scope.entries.len());
    assert_eq!(held, ENDED_CARDS_MAX, "bounded");
    assert!(
        ah_hub_metrics::hub().ended_cards_dropped_total.with(&["evicted"]).get() >= evictions + 10,
        "evictions counted"
    );
    assert!(ah_hub_metrics::hub().ended_cards_entries.with(&[]).get() >= ENDED_CARDS_MAX as f64);
    set_watched(scope, false);
}

/// (e) Without a watcher (here: none started) nothing is cached, and every
/// read reads.
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn without_a_watcher_nothing_is_cached() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let state = unwatched_state(tmp.path()).await;
    ended_session(&state, "ended-e").await;
    card(&state, "ended-e", false).await.flatten().expect("the card");
    assert!(!cached(&state, "ended-e"));
    let _read = hold(state.db.read_pool()).await;
    assert!(
        tokio::time::timeout(AT_ONCE, card(&state, "ended-e", false)).await.is_err(),
        "the next read reads"
    );
}

/// Production 0.6.18 HF9: over an encrypted database (SDS3, the daemon's
/// `daemon.sqlite`) the watcher runs, on its keyed side connection, and an
/// ended card is cached and stays cached through its ticks. The watcher's
/// connection used to be built from the URL alone: unkeyed, its first read
/// failed with "file is not a database", the watcher ended at once, and no
/// ended card was ever cached. The revert check is that connection unkeyed
/// (`side_read_connection` without its `PRAGMA key`): the watcher never runs.
///
/// @tag ah-rest-server
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_ended_card_cache_runs_over_an_encrypted_database() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let path = tmp.path().join("daemon.sqlite");
    let deps =
        crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
            .await
            .expect("mock dependencies");
    let mut state = deps.into_state();
    state.db = Arc::new(
        ah_local_db::Database::open_sqlite_path_keyed(
            &path,
            &Default::default(),
            ah_local_db::SymmetricKey::from_bytes([0x39; 32]),
        )
        .await
        .expect("an encrypted file database"),
    );
    state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
        &state.db,
    )));
    assert!(
        !ah_local_db::sqlite_file_is_plaintext(&path).expect("the header"),
        "the fixture is encrypted"
    );
    crate::wait_state::take_startup_facts(&state, &[], Duration::from_secs(30)).await;
    let scope = scope_of(&state);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !watched(scope) {
        assert!(
            std::time::Instant::now() < deadline,
            "the watcher runs over the encrypted database"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    ended_session(&state, "ended-k").await;
    let first = card(&state, "ended-k", false).await.flatten().expect("the card");
    assert_eq!(first.status, "completed");
    assert!(cached(&state, "ended-k"), "cached once read");
    watcher_ticks(2).await;
    assert!(watched(scope), "still watched after its reads");
    assert!(
        cached(&state, "ended-k"),
        "still cached after the watcher's ticks"
    );
    let _main = hold(state.db.pool()).await;
    let _read = hold(state.db.read_pool()).await;
    tokio::time::timeout(AT_ONCE, card(&state, "ended-k", false))
        .await
        .expect("answered from the cache")
        .flatten()
        .expect("the card");
}

/// A write committed between a card row's read and its fill (the drop
/// generation moved) is not overtaken by the fill.
///
/// @tag ah-rest-server
/// @tag unit
#[test]
#[serial_test::parallel(env)]
fn a_fill_after_a_drop_is_refused() {
    let scope = usize::MAX - 8;
    set_watched(scope, true);
    let row = SessionCardRow {
        session_id: "raced".to_string(),
        status: "completed".to_string(),
        org_id: Some(ORG.to_string()),
        team_id: None,
        ended_at: None,
        wait: None,
        usage_fold: None,
    };
    let generation = drop_generation("raced");
    dropped("raced");
    fill(scope, &row, generation);
    assert!(
        lookup(scope, ORG, "raced").is_none(),
        "the stale fill is refused"
    );
    fill(scope, &row, drop_generation("raced"));
    assert!(lookup(scope, ORG, "raced").is_some());
    set_watched(scope, false);
}
