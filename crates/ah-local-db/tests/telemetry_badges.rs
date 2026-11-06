// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public telemetry badge storage (`specs/Public-Telemetry-Badges.md`;
//! migration `20261105000100_telemetry_badges`): the settings store, the
//! per-user deduplication ledger and the materialized rollup.
//!
//! # Mocks
//!
//! None. Every scenario runs against the real migrated schema, on a SQLite
//! file and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided
//! by the ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its
//! absence fails the test rather than skipping half of it. Each scenario uses
//! fresh user ids, so scenarios sharing the cluster's database never see each
//! other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use std::path::Path;

use ah_domain_types::telemetry_badge::{
    BadgeCommitObservation, BadgePullRequestAction, BadgePullRequestObservation,
    BadgePullRequestStatus, BadgeTheme, BadgeWindow, TelemetryBadgeConfig,
};
use ah_local_db::{
    BadgeLedgerStore, BadgeUserRollupStore, CommitLedgerOutcome, Database, Error,
    MaterializedBadgeRollup, PoolConfig, PostgresConfig, PullRequestLedgerOutcome, SslMode,
    TelemetryBadgeConfigStore,
};
use test_log::TestLog;

fn user() -> String {
    format!("user-{}", uuid::Uuid::new_v4().simple())
}

fn hex(seed: char) -> String {
    std::iter::repeat_n(seed, 64).collect()
}

fn sha(seed: char) -> String {
    std::iter::repeat_n(seed, 40).collect()
}

async fn open_sqlite(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 8,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

fn commit(
    session: &str,
    repo: char,
    commit_sha: char,
    patch: Option<char>,
    lines: (u64, u64),
    at: u64,
) -> BadgeCommitObservation {
    BadgeCommitObservation {
        session_id: session.to_string(),
        repo_fingerprint: hex(repo),
        project_fingerprint: hex('f'),
        commit_sha: sha(commit_sha),
        patch_id_sha256: patch.map(hex),
        lines_added: lines.0,
        lines_removed: lines.1,
        doc_lines_delta: -2,
        observed_at: at,
    }
}

fn request(
    session: &str,
    number: u64,
    action: BadgePullRequestAction,
    head: Option<char>,
    at: u64,
) -> BadgePullRequestObservation {
    BadgePullRequestObservation {
        session_id: session.to_string(),
        repo_fingerprint: hex('a'),
        forge_kind: "github".to_string(),
        pr_number: number,
        head_sha: head.map(sha),
        action,
        observed_at: at,
    }
}

/// Settings default off, save with growing revisions, refuse a taken handle,
/// and drop the materialized rollup in the same transaction.
async fn settings(log: &mut TestLog, db: &Database) {
    let store = TelemetryBadgeConfigStore::new(db.pool());
    let rollups = BadgeUserRollupStore::new(db.pool());
    let alice = user();
    let bob = user();

    let unsaved = store.get(&alice).await.unwrap();
    log.record(format!("unsaved: {unsaved:?}"));
    assert_eq!(
        unsaved.config,
        TelemetryBadgeConfig::default(),
        "never saved: the default"
    );
    assert!(!unsaved.config.enabled, "default off");
    assert_eq!(unsaved.revision, 0);

    let mut config = TelemetryBadgeConfig {
        enabled: true,
        handle: Some(format!("h-{alice}")),
        default_window: BadgeWindow::Days30,
        default_theme: BadgeTheme::Light,
        ..TelemetryBadgeConfig::default()
    };
    config.visibility.expose_git_throughput = true;
    config.visibility.expose_codebase_totals = true;
    assert_eq!(store.save(&alice, &config).await.unwrap(), 1);
    let saved = store.get(&alice).await.unwrap();
    assert_eq!(saved.config, config, "every field round-trips");
    assert_eq!(saved.revision, 1);
    assert_eq!(
        store.user_for_handle(config.handle.as_deref().unwrap()).await.unwrap(),
        Some(alice.clone())
    );
    assert_eq!(
        store.user_for_handle("nobody-has-this").await.unwrap(),
        None
    );

    // A materialized rollup is dropped by the next save.
    let materialized = MaterializedBadgeRollup {
        bucket_start: 300,
        config_revision: 1,
        rollup: "{}".to_string(),
    };
    rollups.put(&alice, &materialized).await.unwrap();
    assert_eq!(
        rollups.get(&alice).await.unwrap(),
        Some(materialized.clone())
    );
    config.visibility.expose_git_throughput = false;
    assert_eq!(
        store.save(&alice, &config).await.unwrap(),
        2,
        "the revision grows"
    );
    assert_eq!(
        rollups.get(&alice).await.unwrap(),
        None,
        "saving invalidated the rollup"
    );
    assert!(!store.get(&alice).await.unwrap().config.visibility.expose_git_throughput);

    // Another user cannot take the handle; nothing of theirs is written.
    let taken = TelemetryBadgeConfig {
        handle: config.handle.clone(),
        ..TelemetryBadgeConfig::default()
    };
    match store.save(&bob, &taken).await {
        Err(Error::Conflict(_)) => {}
        other => panic!("a taken handle is a conflict, got {other:?}"),
    }
    assert_eq!(
        store.get(&bob).await.unwrap().revision,
        0,
        "bob saved nothing"
    );

    // Direct invalidation and the rollup store's own replace.
    rollups.put(&bob, &materialized).await.unwrap();
    let newer = MaterializedBadgeRollup {
        bucket_start: 600,
        ..materialized.clone()
    };
    rollups.put(&bob, &newer).await.unwrap();
    assert_eq!(rollups.get(&bob).await.unwrap(), Some(newer));
    assert!(rollups.invalidate(&bob).await.unwrap());
    assert!(!rollups.invalidate(&bob).await.unwrap(), "already gone");
}

/// The commit ledger counts a commit once by id and once by change, moves a
/// rebased row to the newest id, and keeps repositories and users apart.
async fn commit_ledger(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    let bob = user();

    // Session 1 creates the commit; session 2 (finalization of another
    // session, a replay) records the same id.
    let first = commit("s1", 'a', '1', Some('p'), (10, 3), 1_000);
    assert_eq!(
        ledger.record_commit(&alice, &first).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    let again = commit("s2", 'a', '1', Some('p'), (10, 3), 900);
    assert_eq!(
        ledger.record_commit(&alice, &again).await.unwrap(),
        CommitLedgerOutcome::SameCommit
    );

    // Session 3 rebased it: new id, same change. Its numstat differs
    // (whitespace the patch id ignores) and must not replace the counts.
    let rebased = commit("s3", 'a', '2', Some('p'), (11, 4), 2_000);
    assert_eq!(
        ledger.record_commit(&alice, &rebased).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );
    // A late replay of the pre-rebase id: still one commit, and the row
    // keeps the more recently observed id.
    let late = commit("s4", 'a', '1', Some('p'), (10, 3), 1_500);
    assert_eq!(
        ledger.record_commit(&alice, &late).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );

    // The same change cherry-picked into another repository counts there.
    let other_repo = commit("s5", 'b', '3', Some('p'), (10, 3), 2_500);
    assert_eq!(
        ledger.record_commit(&alice, &other_repo).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    // Commits without a patch id never match each other by change.
    for (id, at) in [('4', 3_000), ('5', 3_100)] {
        let merge = commit("s5", 'a', id, None, (0, 0), at);
        assert_eq!(
            ledger.record_commit(&alice, &merge).await.unwrap(),
            CommitLedgerOutcome::Counted
        );
    }
    // Another user's ledger is separate.
    assert_eq!(
        ledger.record_commit(&bob, &first).await.unwrap(),
        CommitLedgerOutcome::Counted
    );

    let rows = ledger.commits(&alice).await.unwrap();
    log.record(format!("alice's ledger: {rows:#?}"));
    assert_eq!(
        rows.len(),
        4,
        "one rebased commit, one picked copy, two merges"
    );
    let rebased_row = rows
        .iter()
        .find(|row| row.repo_fingerprint == hex('a') && row.patch_id_sha256 == Some(hex('p')))
        .expect("the rebased commit");
    assert_eq!(rebased_row.commit_sha, sha('2'), "the newest observed id");
    assert_eq!(
        (rebased_row.lines_added, rebased_row.lines_removed),
        (10, 3),
        "first counts"
    );
    assert_eq!(
        rebased_row.first_observed_at, 900,
        "the earliest observation of any form"
    );
    assert_eq!(rebased_row.last_observed_at, 2_000);
    assert_eq!(rebased_row.first_session_id, "s1");
    assert_eq!(rebased_row.doc_lines_delta, -2);
    let added: u64 = rows.iter().map(|row| row.lines_added).sum();
    assert_eq!(added, 20, "the change counted once per repository");
    assert_eq!(ledger.commits(&bob).await.unwrap().len(), 1);
}

/// A commit first recorded without its patch id gains it later: the patch id
/// travels in an event of its own after the commit event
/// (`specs/Live-Upgrades.md` LU-AREQ7), so a materialization can run between
/// the two, and a build that predates patch ids never sends it. Once known, the
/// patch id lets a rebase of that commit match it by change.
async fn late_patch_id(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    let bare = commit("s1", 'a', '1', None, (10, 3), 1_000);
    assert_eq!(
        ledger.record_commit(&alice, &bare).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    let with_patch = commit("s1", 'a', '1', Some('p'), (10, 3), 1_000);
    assert_eq!(
        ledger.record_commit(&alice, &with_patch).await.unwrap(),
        CommitLedgerOutcome::SameCommit
    );
    let rebased = commit("s2", 'a', '2', Some('p'), (10, 3), 2_000);
    assert_eq!(
        ledger.record_commit(&alice, &rebased).await.unwrap(),
        CommitLedgerOutcome::SameChange,
        "the late patch id was kept, so the rebase is the same change"
    );

    // A patch id another row of the repository already holds is not copied
    // onto a second row, which the unique index would refuse.
    let other = commit("s3", 'a', '3', None, (1, 0), 3_000);
    assert_eq!(
        ledger.record_commit(&alice, &other).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    let clash = commit("s3", 'a', '3', Some('p'), (1, 0), 3_000);
    assert_eq!(
        ledger.record_commit(&alice, &clash).await.unwrap(),
        CommitLedgerOutcome::SameCommit
    );
    let rows = ledger.commits(&alice).await.unwrap();
    log.record(format!("late patch id ledger: {rows:#?}"));
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter().filter(|row| row.patch_id_sha256 == Some(hex('p'))).count(),
        1
    );
}

/// The request ledger: opened then merged folds into one row; an update of a
/// request no session opened is not admitted; heads move to the newest.
async fn request_ledger(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    use BadgePullRequestAction::{Merged, Opened, Updated};

    assert_eq!(
        ledger
            .record_pull_request(&alice, &request("s1", 7, Updated, Some('9'), 50))
            .await
            .unwrap(),
        PullRequestLedgerOutcome::Ignored,
        "an update alone admits nothing"
    );
    for observation in [
        request("s1", 7, Opened, Some('1'), 100),
        request("s2", 7, Opened, None, 90),
        request("s2", 7, Updated, Some('2'), 200),
        request("s3", 7, Updated, Some('0'), 150),
        request("s3", 7, Merged, None, 300),
        request("s4", 7, Opened, None, 400),
        request("s4", 8, Merged, Some('8'), 500),
    ] {
        ledger.record_pull_request(&alice, &observation).await.unwrap();
    }
    let rows = ledger.pull_requests(&alice).await.unwrap();
    log.record(format!("requests: {rows:#?}"));
    assert_eq!(rows.len(), 2);
    let seven = &rows[0];
    assert_eq!(seven.pr_number, 7);
    assert_eq!(
        seven.status,
        BadgePullRequestStatus::Merged,
        "merged is final"
    );
    assert_eq!(seven.opened_at, Some(90), "the earliest opening");
    assert_eq!(seven.merged_at, Some(300));
    assert_eq!(
        seven.latest_head_sha,
        Some(sha('2')),
        "the most recently observed head"
    );
    assert_eq!(seven.first_session_id, "s1");
    assert!(
        !seven.forge_verified,
        "only forge confirmation (M3) sets it"
    );
    let eight = &rows[1];
    assert_eq!(
        (eight.status, eight.opened_at, eight.merged_at),
        (BadgePullRequestStatus::Merged, None, Some(500))
    );
}

/// A user's sessions are the sessions of the tasks they created.
async fn user_sessions(db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    for (task, owner) in [
        (format!("t1-{suffix}"), Some(alice.as_str())),
        (format!("t2-{suffix}"), None),
    ] {
        let sql = ah_local_db::dialect::portable(
            db.pool(),
            "INSERT INTO tasks (id, prompt, created_by_user_id) VALUES (?, 'p', ?)",
        )
        .await
        .unwrap();
        sqlx::query(&sql).bind(&task).bind(owner).execute(db.pool()).await.unwrap();
        for n in 0..2 {
            let sql = ah_local_db::dialect::portable(
                db.pool(),
                "INSERT INTO sessions (id, task_id, status, started_at) \
                 VALUES (?, ?, 'completed', '2026-11-05T00:00:00Z')",
            )
            .await
            .unwrap();
            sqlx::query(&sql)
                .bind(format!("{task}-s{n}"))
                .bind(&task)
                .execute(db.pool())
                .await
                .unwrap();
        }
    }
    assert_eq!(
        ledger.user_session_ids(&alice).await.unwrap(),
        vec![format!("t1-{suffix}-s0"), format!("t1-{suffix}-s1")],
        "only the sessions of alice's task"
    );
    assert!(ledger.user_session_ids(&user()).await.unwrap().is_empty());
}

/// Concurrent writers (two replicas materializing the same user, or a
/// replay racing a finalization): many observations of one change, under its
/// original id and its rebased id, recorded at once on separate pool
/// connections, leave exactly one row and count exactly once.
async fn concurrent_commit_writers(log: &mut TestLog, db: &Database) {
    let alice = user();
    let mut writers = Vec::new();
    for writer in 0..16u64 {
        let db = db.clone();
        let alice = alice.clone();
        // Even writers see the original id, odd ones the rebased id; every
        // observation carries the same change and its own time.
        let id = if writer % 2 == 0 { '6' } else { '7' };
        let observation = commit(
            &format!("s{writer}"),
            'c',
            id,
            Some('q'),
            (5, 1),
            4_000 + writer,
        );
        writers.push(tokio::spawn(async move {
            BadgeLedgerStore::new(db.pool()).record_commit(&alice, &observation).await
        }));
    }
    let mut outcomes = Vec::new();
    for writer in writers {
        outcomes.push(writer.await.expect("writer task").expect("record commit"));
    }
    log.record(format!("concurrent outcomes: {outcomes:?}"));
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == CommitLedgerOutcome::Counted)
            .count(),
        1,
        "exactly one writer counts the change: {outcomes:?}"
    );
    let rows = BadgeLedgerStore::new(db.pool()).commits(&alice).await.unwrap();
    assert_eq!(rows.len(), 1, "one row for the change: {rows:#?}");
    assert_eq!(rows[0].first_observed_at, 4_000, "the earliest observation");
    assert_eq!(rows[0].last_observed_at, 4_015, "the latest observation");
    assert_eq!(
        rows[0].commit_sha,
        sha('7'),
        "the id of the latest observation (writer 15, a rebased one)"
    );
    assert_eq!((rows[0].lines_added, rows[0].lines_removed), (5, 1));
}

async fn all(log: &mut TestLog, db: &Database) {
    settings(log, db).await;
    commit_ledger(log, db).await;
    late_patch_id(log, db).await;
    concurrent_commit_writers(log, db).await;
    request_ledger(log, db).await;
    user_sessions(db).await;
}

#[tokio::test]
async fn telemetry_badge_storage_on_sqlite() {
    let mut log = TestLog::new("telemetry-badges-sqlite");
    let dir = tempfile::tempdir().unwrap();
    let db = open_sqlite(&dir.path().join("local.sqlite")).await;
    all(&mut log, &db).await;
}

#[tokio::test]
async fn telemetry_badge_storage_on_postgres() {
    let mut log = TestLog::new("telemetry-badges-postgres");
    let db = open_postgres().await;
    all(&mut log, &db).await;
}
