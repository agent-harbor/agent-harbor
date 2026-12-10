// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public telemetry badge storage (`specs/Public-Telemetry-Badges.md`;
//! migrations `20261105000100_telemetry_badges`,
//! `20261107000400_telemetry_badge_orgs` and
//! `20261113000300_telemetry_badge_message_digest`): the settings store, the
//! per-user deduplication ledger, the materialized rollup, the organization
//! opt-out, the per-organization observations behind each ledger row and the
//! organization a row counts under (migration
//! `20261204000200_telemetry_badge_org_observations`), each row's
//! message digest (and the message rule read over the stored rows), and the
//! sessions a badge owner owns (the local owner of a single-user
//! installation included) and the owner of one session, which the ledger
//! write at recording ingest reads.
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
    BADGE_MESSAGE_MATCH_WINDOW_SECS, BadgeCommitObservation, BadgeForgeMerge, BadgeOrgExclusions,
    BadgePullRequestAction, BadgePullRequestObservation, BadgePullRequestStatus, BadgeTheme,
    BadgeWindow, TelemetryBadgeConfig, fold_message_duplicates,
};
use ah_local_db::{
    BADGE_REQUEST_EVENT_KINDS, BadgeLedgerStore, BadgeObserver, BadgeOrgSettingsStore,
    BadgeOwnedSession, BadgeSessionOwnership, BadgeUserRollupStore, CommitLedgerOutcome,
    DEFAULT_TENANT_ID, Database, Error, MaterializedBadgeRollup, PoolConfig, PostgresConfig,
    PullRequestLedgerOutcome, SslMode, TelemetryBadgeConfigStore, badge_owned_request_events_sql,
};
use test_log::TestLog;

/// `user` observing in the default organization, as every observation of
/// the single-tenant scenarios below is.
fn by(user: &str) -> BadgeObserver<'_> {
    BadgeObserver {
        user_id: user,
        org_id: DEFAULT_TENANT_ID,
    }
}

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
        message_digest_sha256: None,
        lines_added: lines.0,
        lines_removed: lines.1,
        doc_lines_delta: -2,
        observed_at: at,
    }
}

/// `observation` carrying the message digest `seed` stands for.
fn with_message(observation: BadgeCommitObservation, seed: char) -> BadgeCommitObservation {
    BadgeCommitObservation {
        message_digest_sha256: Some(hex(seed)),
        ..observation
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
        ledger.record_commit(&by(&alice), &first).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    let again = commit("s2", 'a', '1', Some('p'), (10, 3), 900);
    assert_eq!(
        ledger.record_commit(&by(&alice), &again).await.unwrap(),
        CommitLedgerOutcome::SameCommit
    );

    // Session 3 rebased it: new id, same change. Its numstat differs
    // (whitespace the patch id ignores) and must not replace the counts.
    let rebased = commit("s3", 'a', '2', Some('p'), (11, 4), 2_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &rebased).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );
    // A late replay of the pre-rebase id: still one commit, and the row
    // keeps the more recently observed id.
    let late = commit("s4", 'a', '1', Some('p'), (10, 3), 1_500);
    assert_eq!(
        ledger.record_commit(&by(&alice), &late).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );

    // The same change cherry-picked into another repository counts there.
    let other_repo = commit("s5", 'b', '3', Some('p'), (10, 3), 2_500);
    assert_eq!(
        ledger.record_commit(&by(&alice), &other_repo).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    // Commits without a patch id never match each other by change.
    for (id, at) in [('4', 3_000), ('5', 3_100)] {
        let merge = commit("s5", 'a', id, None, (0, 0), at);
        assert_eq!(
            ledger.record_commit(&by(&alice), &merge).await.unwrap(),
            CommitLedgerOutcome::Counted
        );
    }
    // Another user's ledger is separate.
    assert_eq!(
        ledger.record_commit(&by(&bob), &first).await.unwrap(),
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
        ledger.record_commit(&by(&alice), &bare).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    let with_patch = commit("s1", 'a', '1', Some('p'), (10, 3), 1_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &with_patch).await.unwrap(),
        CommitLedgerOutcome::SameCommit
    );
    let rebased = commit("s2", 'a', '2', Some('p'), (10, 3), 2_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &rebased).await.unwrap(),
        CommitLedgerOutcome::SameChange,
        "the late patch id was kept, so the rebase is the same change"
    );

    // A commit recorded before patch ids existed (session s3's row has none)
    // that is later observed with the patch id another row of the repository
    // holds (s2's rebase of the same change): the two rows are one change
    // counted twice, and they merge. The merged row keeps the first observed
    // form's lines and first session (s1's commit, observed at 1 000), the
    // earliest and latest observation times, and the most recently observed
    // id.
    let unpatched = commit("s3", 'a', '3', None, (7, 7), 500);
    assert_eq!(
        ledger.record_commit(&by(&alice), &unpatched).await.unwrap(),
        CommitLedgerOutcome::Counted,
        "an old recording: no patch id, so no match by change"
    );
    assert_eq!(
        ledger.commits(&alice).await.unwrap().len(),
        2,
        "counted twice"
    );
    let reobserved = commit("s4", 'a', '3', Some('p'), (7, 7), 3_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &reobserved).await.unwrap(),
        CommitLedgerOutcome::SameChange,
        "the re-observed commit gains its patch id and folds into the holder"
    );
    let rows = ledger.commits(&alice).await.unwrap();
    log.record(format!("late patch id ledger: {rows:#?}"));
    assert_eq!(rows.len(), 1, "one change, one row: {rows:#?}");
    let merged = &rows[0];
    assert_eq!(merged.patch_id_sha256, Some(hex('p')));
    assert_eq!(merged.commit_sha, sha('3'), "the most recently observed id");
    assert_eq!(
        (merged.lines_added, merged.lines_removed),
        (7, 7),
        "the lines of the earliest observed form (s3's, at 500)"
    );
    assert_eq!(merged.first_session_id, "s3");
    assert_eq!(
        (merged.first_observed_at, merged.last_observed_at),
        (500, 3_000)
    );
    // Observed again under either id: still one row, nothing more counts.
    for id in ['1', '2', '3'] {
        let again = commit("s5", 'a', id, Some('p'), (1, 1), 3_100);
        assert_ne!(
            ledger.record_commit(&by(&alice), &again).await.unwrap(),
            CommitLedgerOutcome::Counted
        );
    }
    assert_eq!(ledger.commits(&alice).await.unwrap().len(), 1);

    // The patch holder is an unrelated row: a commit without a patch id whose
    // re-observation carries none merges with nothing.
    let merge_commit = commit("s6", 'a', '9', None, (0, 0), 4_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &merge_commit).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    assert_eq!(
        ledger.record_commit(&by(&alice), &merge_commit).await.unwrap(),
        CommitLedgerOutcome::SameCommit
    );
    assert_eq!(ledger.commits(&alice).await.unwrap().len(), 2);
}

/// A patch-less observation of a commit id a rebase moved the row away from
/// (issue 2026-12-04, "a patch-less badge observation of a rebased-away
/// commit id adds a second ledger row"): the commit event of a session can
/// reach the server before its patch id event (`specs/Live-Upgrades.md`
/// LU-AREQ7), after a rebase already moved the row to a newer id. No row
/// holds the old id any more and the observation carries no patch id, but an
/// earlier observation of that id gave it one (§2 "Joining a commit's
/// observations to its row"), so it is the same change: it joins the moved
/// row instead of counting a second time.
async fn rebased_away_without_patch_id(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    let none = BadgeOrgExclusions::default();

    let original = commit("s1", 'a', '1', Some('p'), (10, 3), 1_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &original).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    let rebased = commit("s2", 'a', '2', Some('p'), (11, 4), 2_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &rebased).await.unwrap(),
        CommitLedgerOutcome::SameChange,
        "the rebase moves the row to the newer id"
    );
    // Session 3's commit event for the old id, before its patch id event.
    let late_bare = commit("s3", 'a', '1', None, (12, 5), 1_500);
    assert_eq!(
        ledger.record_commit(&by(&alice), &late_bare).await.unwrap(),
        CommitLedgerOutcome::SameChange,
        "the old id's patch id is known from its earlier observation"
    );
    let rows = ledger.commits(&alice).await.unwrap();
    log.record(format!("rebased-away ledger: {rows:#?}"));
    assert_eq!(rows.len(), 1, "one change, one row: {rows:#?}");
    let row = &rows[0];
    assert_eq!(row.patch_id_sha256, Some(hex('p')));
    assert_eq!(
        row.commit_sha,
        sha('2'),
        "the most recently observed id stays (the late observation is older)"
    );
    assert_eq!(
        (row.lines_added, row.lines_removed),
        (10, 3),
        "a later observation never adds lines"
    );
    assert_eq!(
        (row.first_observed_at, row.last_observed_at),
        (1_000, 2_000)
    );
    assert_eq!(row.first_session_id, "s1");
    assert_eq!(
        ledger.counted_commits(&alice, &none).await.unwrap().len(),
        1,
        "the change counts once"
    );

    // Its patch id event then arrives: still the same change.
    let late_patched = commit("s3", 'a', '1', Some('p'), (12, 5), 1_500);
    assert_eq!(
        ledger.record_commit(&by(&alice), &late_patched).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );
    assert_eq!(ledger.commits(&alice).await.unwrap().len(), 1);

    // A patch-less observation that is the most recent one moves the row's
    // id back to the id it names, as any observation of the change would.
    let newest_bare = commit("s4", 'a', '1', None, (12, 5), 3_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &newest_bare).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );
    let rows = ledger.commits(&alice).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(
        rows[0].commit_sha,
        sha('1'),
        "the most recently observed id"
    );
    assert_eq!(
        (rows[0].first_observed_at, rows[0].last_observed_at),
        (1_000, 3_000)
    );
    assert_eq!((rows[0].lines_added, rows[0].lines_removed), (10, 3));

    // Control: an id never observed, without a patch id, is a new commit.
    let unseen = commit("s5", 'a', '9', None, (4, 0), 4_000);
    assert_eq!(
        ledger.record_commit(&by(&alice), &unseen).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    assert_eq!(ledger.commits(&alice).await.unwrap().len(), 2);
    assert_eq!(
        ledger.counted_commits(&alice, &none).await.unwrap().len(),
        2
    );
}

/// Message digests in the ledger (§ "Commit & PR Deduplication Ledger",
/// "Commits without a patch id"): a row stores the digest it was first
/// observed with, and a legacy row without one gains it when a later session
/// re-observes the commit with one, through each of the ledger's paths (the
/// same id, the same patch id, a merge into the patch holder); a known digest
/// is never replaced. Over the stored rows, the message rule then counts a
/// row without a patch id once with the row of the same message.
async fn message_digests(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    let day = 86_400;

    // A legacy merge commit: no patch id, and no digest (recorded before
    // either existed). Its re-creation by a rebase (`git rebase
    // --rebase-merges`) has another id, no patch id either, and the digest of
    // the same message. Until the legacy row learns its digest the two count
    // twice.
    let legacy = commit("s1", 'a', '1', None, (0, 0), 10 * day);
    assert_eq!(
        ledger.record_commit(&by(&alice), &legacy).await.unwrap(),
        CommitLedgerOutcome::Counted
    );
    let rebased = with_message(commit("s2", 'a', '2', None, (0, 0), 12 * day), 'm');
    assert_eq!(
        ledger.record_commit(&by(&alice), &rebased).await.unwrap(),
        CommitLedgerOutcome::Counted,
        "no patch id: the ledger itself never matches it by change"
    );
    let rows = ledger.commits(&alice).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0].message_digest_sha256, None,
        "the legacy row has none"
    );
    assert_eq!(rows[1].message_digest_sha256, Some(hex('m')));
    assert_eq!(
        fold_message_duplicates(&rows).len(),
        2,
        "a row without a digest counts on its own"
    );

    // A later session re-observes the legacy commit with its digest (same
    // user, repository and id): the row gains it, and the rule now counts the
    // two once, at the earliest observation, with the earliest form's lines.
    let reobserved = with_message(commit("s3", 'a', '1', None, (0, 0), 30 * day), 'm');
    assert_eq!(
        ledger.record_commit(&by(&alice), &reobserved).await.unwrap(),
        CommitLedgerOutcome::SameCommit
    );
    let rows = ledger.commits(&alice).await.unwrap();
    log.record(format!("message digest ledger: {rows:#?}"));
    assert_eq!(rows.len(), 2, "the ledger keeps both rows");
    assert!(rows.iter().all(|row| row.message_digest_sha256 == Some(hex('m'))));
    let counted = fold_message_duplicates(&rows);
    assert_eq!(counted.len(), 1, "one commit: {counted:#?}");
    assert_eq!(
        counted[0].commit_sha,
        sha('1'),
        "the earlier row absorbs the later"
    );
    assert_eq!(counted[0].first_observed_at, 10 * day);
    assert_eq!(counted[0].last_observed_at, 30 * day);

    // A known digest is never replaced by a later observation's.
    let reworded = with_message(commit("s4", 'a', '1', None, (0, 0), 31 * day), 'x');
    ledger.record_commit(&by(&alice), &reworded).await.unwrap();
    let rows = ledger.commits(&alice).await.unwrap();
    assert!(rows.iter().all(|row| row.message_digest_sha256 == Some(hex('m'))));

    // The same patch id under a new id fills in the holder's missing digest.
    let bob = user();
    let first = commit("s5", 'b', '5', Some('p'), (4, 1), 100);
    ledger.record_commit(&by(&bob), &first).await.unwrap();
    let rebase = with_message(commit("s6", 'b', '6', Some('p'), (4, 1), 200), 'n');
    assert_eq!(
        ledger.record_commit(&by(&bob), &rebase).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );
    let rows = ledger.commits(&bob).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].message_digest_sha256, Some(hex('n')));

    // A merge into the patch holder keeps the holder's digest, or takes the
    // merged row's when the holder has none.
    let carol = user();
    let holder = commit("s7", 'c', '7', Some('q'), (2, 2), 300);
    ledger.record_commit(&by(&carol), &holder).await.unwrap();
    let unpatched = with_message(commit("s8", 'c', '8', None, (2, 2), 250), 'o');
    ledger.record_commit(&by(&carol), &unpatched).await.unwrap();
    let reobserved = commit("s9", 'c', '8', Some('q'), (2, 2), 400);
    assert_eq!(
        ledger.record_commit(&by(&carol), &reobserved).await.unwrap(),
        CommitLedgerOutcome::SameChange
    );
    let rows = ledger.commits(&carol).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].message_digest_sha256, Some(hex('o')));

    // Outside the window, the same message in the same repository is two
    // commits; in another repository it is another commit.
    let dave = user();
    let window = BADGE_MESSAGE_MATCH_WINDOW_SECS;
    for observation in [
        with_message(commit("t1", 'd', '1', None, (1, 0), 1_000), 'w'),
        with_message(
            commit("t2", 'd', '2', None, (1, 0), 1_000 + window + 1),
            'w',
        ),
        with_message(commit("t3", 'e', '3', None, (1, 0), 1_000), 'w'),
    ] {
        ledger.record_commit(&by(&dave), &observation).await.unwrap();
    }
    let rows = ledger.commits(&dave).await.unwrap();
    assert_eq!(fold_message_duplicates(&rows).len(), 3);
}

/// The request ledger: opened then merged folds into one row; an update of a
/// request no session opened is not admitted; heads move to the newest.
async fn request_ledger(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    use BadgePullRequestAction::{Merged, Opened, Updated};

    assert_eq!(
        ledger
            .record_pull_request(&by(&alice), &request("s1", 7, Updated, Some('9'), 50))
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
        ledger.record_pull_request(&by(&alice), &observation).await.unwrap();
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

/// A forge's signed merge confirmation (§ "Optional Forge Webhook
/// Verification", `BadgeLedgerStore::confirm_forge_merge`): it confirms a
/// request row whose user produced or last saw the merged head (the row's
/// latest head, or a commit of that user's ledger in the repository), keeps
/// the earliest merge time, drops the confirmed users' rollups, never
/// inserts a row, and changes nothing on a repeat. The scenario's repository
/// is fresh, because a confirmation speaks for every user's row of a request
/// and scenarios share the PostgreSQL database.
async fn forge_merge_confirmation(log: &mut TestLog, db: &Database) {
    use BadgePullRequestAction::{Merged, Opened};
    let ledger = BadgeLedgerStore::new(db.pool());
    let rollups = BadgeUserRollupStore::new(db.pool());
    let repo = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let (alice, bob, carol) = (user(), user(), user());
    let observe = |session: &str, action, head: Option<char>, at| BadgePullRequestObservation {
        repo_fingerprint: repo.clone(),
        ..request(session, 7, action, head, at)
    };
    // alice saw head '1' and merged it in a session at 300; bob opened the
    // request without a head but committed '2' in the repository; carol
    // saw only head '3'.
    for (who, observation) in [
        (&alice, observe("a1", Opened, Some('1'), 100)),
        (&alice, observe("a2", Merged, None, 300)),
        (&bob, observe("b1", Opened, None, 100)),
        (&carol, observe("c1", Opened, Some('3'), 100)),
    ] {
        ledger.record_pull_request(&by(who), &observation).await.unwrap();
    }
    let bobs_commit = BadgeCommitObservation {
        repo_fingerprint: repo.clone(),
        ..commit("b1", 'a', '2', None, (1, 0), 150)
    };
    ledger.record_commit(&by(&bob), &bobs_commit).await.unwrap();
    for who in [&alice, &bob, &carol] {
        rollups
            .put(
                who,
                &MaterializedBadgeRollup {
                    bucket_start: 0,
                    config_revision: 0,
                    rollup: "{}".into(),
                },
            )
            .await
            .unwrap();
    }
    let merge = |number: u64, head: char, at: u64| BadgeForgeMerge {
        repo_fingerprint: repo.clone(),
        forge_kind: "github".into(),
        pr_number: number,
        head_sha: sha(head),
        merged_at: at,
    };

    // Matches nothing: another number, another head, another forge.
    let gitlab = BadgeForgeMerge {
        forge_kind: "gitlab".into(),
        ..merge(7, '1', 2_000)
    };
    for unmatched in [merge(9, '1', 2_000), merge(7, '9', 2_000), gitlab] {
        assert_eq!(
            ledger.confirm_forge_merge(&unmatched).await.unwrap(),
            Vec::<String>::new(),
            "{unmatched:?}"
        );
    }
    // Head '1' is alice's latest head: her row alone; the session merge time
    // (300) is earlier than the forge's and stays.
    assert_eq!(
        ledger.confirm_forge_merge(&merge(7, '1', 2_000)).await.unwrap(),
        vec![alice.clone()]
    );
    // Head '2' is a commit of bob's ledger: his row alone.
    assert_eq!(
        ledger.confirm_forge_merge(&merge(7, '2', 2_000)).await.unwrap(),
        vec![bob.clone()]
    );
    // Repeats change nothing.
    for head in ['1', '2'] {
        assert!(
            ledger.confirm_forge_merge(&merge(7, head, 2_000)).await.unwrap().is_empty(),
            "repeat of head {head}"
        );
    }
    // An earlier forge time than the stored one moves the merge time back.
    assert_eq!(
        ledger.confirm_forge_merge(&merge(7, '1', 200)).await.unwrap(),
        vec![alice.clone()]
    );

    let (alices, bobs, carols) = (
        ledger.pull_requests(&alice).await.unwrap(),
        ledger.pull_requests(&bob).await.unwrap(),
        ledger.pull_requests(&carol).await.unwrap(),
    );
    log.record(format!(
        "alice: {alices:#?}\nbob: {bobs:#?}\ncarol: {carols:#?}"
    ));
    for rows in [&alices, &bobs, &carols] {
        assert_eq!(rows.len(), 1, "a confirmation never inserts: {rows:?}");
    }
    assert_eq!(
        (
            alices[0].status,
            alices[0].forge_verified,
            alices[0].merged_at
        ),
        (BadgePullRequestStatus::Merged, true, Some(200))
    );
    assert_eq!(
        (bobs[0].status, bobs[0].forge_verified, bobs[0].merged_at),
        (BadgePullRequestStatus::Merged, true, Some(2_000))
    );
    assert_eq!(
        (
            carols[0].status,
            carols[0].forge_verified,
            carols[0].merged_at
        ),
        (BadgePullRequestStatus::Opened, false, None),
        "carol never saw a merged head"
    );
    assert_eq!(
        rollups.get(&alice).await.unwrap(),
        None,
        "alice's rollup dropped"
    );
    assert_eq!(
        rollups.get(&bob).await.unwrap(),
        None,
        "bob's rollup dropped"
    );
    assert!(
        rollups.get(&carol).await.unwrap().is_some(),
        "carol's rollup kept"
    );
}

/// A merge observed in Git (§ "Merges observed in Git",
/// `BadgePullRequestAction::MergeObserved`): update-only, on the observer's
/// own row, at a head the observer's sessions produced or last saw. It never
/// inserts (an unknown request, or one only updated), ignores another head,
/// marks the row merged at the earliest time without forge verification,
/// changes nothing on a repeat, never touches another user's row of the same
/// request, and a later forge confirmation still verifies the row.
async fn merge_observation(log: &mut TestLog, db: &Database) {
    use BadgePullRequestAction::{MergeObserved, Opened, Updated};
    let ledger = BadgeLedgerStore::new(db.pool());
    let repo = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let (alice, bob) = (user(), user());
    let observe =
        |session: &str, number, action, head: Option<char>, at| BadgePullRequestObservation {
            repo_fingerprint: repo.clone(),
            ..request(session, number, action, head, at)
        };
    let rows = |who: &str| {
        let ledger = BadgeLedgerStore::new(db.pool());
        let who = who.to_string();
        async move { ledger.pull_requests(&who).await.unwrap() }
    };

    // An unknown request and one only updated: nothing is inserted.
    ledger
        .record_pull_request(&by(&alice), &observe("a0", 3, Updated, Some('3'), 50))
        .await
        .unwrap();
    for number in [2, 3] {
        assert_eq!(
            ledger
                .record_pull_request(
                    &by(&alice),
                    &observe("a9", number, MergeObserved, Some('3'), 60)
                )
                .await
                .unwrap(),
            PullRequestLedgerOutcome::Ignored,
            "request {number}"
        );
    }
    assert!(
        rows(&alice).await.is_empty(),
        "a merge observation inserts nothing"
    );

    // alice opened request 7 at head '1' and committed '2' in the
    // repository; bob opened the same request at head '1' too.
    ledger
        .record_pull_request(&by(&alice), &observe("a1", 7, Opened, Some('1'), 100))
        .await
        .unwrap();
    let alices_commit = BadgeCommitObservation {
        repo_fingerprint: repo.clone(),
        ..commit("a1", 'a', '2', None, (1, 0), 110)
    };
    ledger.record_commit(&by(&alice), &alices_commit).await.unwrap();
    ledger
        .record_pull_request(&by(&bob), &observe("b1", 7, Opened, Some('1'), 100))
        .await
        .unwrap();

    // Another head (no session of alice's saw it on the request): ignored.
    assert_eq!(
        ledger
            .record_pull_request(
                &by(&alice),
                &observe("a2", 7, MergeObserved, Some('9'), 500)
            )
            .await
            .unwrap(),
        PullRequestLedgerOutcome::Ignored
    );
    assert_eq!(rows(&alice).await[0].status, BadgePullRequestStatus::Opened);
    // A head of alice's commit ledger marks it merged.
    assert_eq!(
        ledger
            .record_pull_request(
                &by(&alice),
                &observe("a2", 7, MergeObserved, Some('2'), 500)
            )
            .await
            .unwrap(),
        PullRequestLedgerOutcome::MergeObserved
    );
    // The latest head, observed earlier, moves the merge time back; a
    // repeat, or a later observation, changes nothing.
    assert_eq!(
        ledger
            .record_pull_request(
                &by(&alice),
                &observe("a3", 7, MergeObserved, Some('1'), 400)
            )
            .await
            .unwrap(),
        PullRequestLedgerOutcome::MergeObserved
    );
    for at in [400, 600] {
        assert_eq!(
            ledger
                .record_pull_request(&by(&alice), &observe("a3", 7, MergeObserved, Some('1'), at))
                .await
                .unwrap(),
            PullRequestLedgerOutcome::Ignored,
            "repeat at {at}"
        );
    }
    let alices = rows(&alice).await;
    let bobs = rows(&bob).await;
    log.record(format!(
        "merge observation: alice {alices:#?}\nbob {bobs:#?}"
    ));
    assert_eq!(alices.len(), 1);
    assert_eq!(
        (
            alices[0].status,
            alices[0].merged_at,
            alices[0].forge_verified,
            alices[0].latest_head_sha.clone(),
            alices[0].opened_at
        ),
        (
            BadgePullRequestStatus::Merged,
            Some(400),
            false,
            Some(sha('1')),
            Some(100)
        ),
        "merged at the earliest observation, not forge-verified, head and opening kept"
    );
    assert_eq!(
        (bobs[0].status, bobs[0].merged_at, bobs[0].forge_verified),
        (BadgePullRequestStatus::Opened, None, false),
        "another user's row of the same request is untouched"
    );

    // A later forge confirmation verifies alice's row (and bob's, whose
    // latest head it also is), keeping alice's earlier merge time.
    let confirmed = ledger
        .confirm_forge_merge(&BadgeForgeMerge {
            repo_fingerprint: repo.clone(),
            forge_kind: "github".into(),
            pr_number: 7,
            head_sha: sha('1'),
            merged_at: 2_000,
        })
        .await
        .unwrap();
    let mut expected = vec![alice.clone(), bob.clone()];
    expected.sort();
    assert_eq!(confirmed, expected);
    let alices = rows(&alice).await;
    assert_eq!(
        (
            alices[0].status,
            alices[0].merged_at,
            alices[0].forge_verified
        ),
        (BadgePullRequestStatus::Merged, Some(400), true)
    );
}

/// Insert a task (with its creator, or none) in `org` and two sessions of it.
async fn task_with_sessions(db: &Database, task: &str, owner: Option<&str>, org: &str) {
    // `org_id` is a UUID column on PostgreSQL and text on SQLite.
    let org_param = match db.backend() {
        ah_local_db::DatabaseBackend::Postgres => "CAST(? AS UUID)",
        _ => "?",
    };
    // The organization row tasks reference (a foreign key on PostgreSQL).
    let sql = ah_local_db::dialect::portable(
        db.pool(),
        &format!(
            "INSERT INTO orgs (id, name, slug, status) VALUES ({org_param}, 'o', ?, 'active') \
             ON CONFLICT DO NOTHING"
        ),
    )
    .await
    .unwrap();
    sqlx::query(&sql)
        .bind(org)
        .bind(format!("badge-{org}"))
        .execute(db.pool())
        .await
        .unwrap();
    let sql = ah_local_db::dialect::portable(
        db.pool(),
        &format!(
            "INSERT INTO tasks (id, prompt, created_by_user_id, org_id) \
             VALUES (?, 'p', ?, {org_param})"
        ),
    )
    .await
    .unwrap();
    sqlx::query(&sql)
        .bind(task)
        .bind(owner)
        .bind(org)
        .execute(db.pool())
        .await
        .unwrap();
    for n in 0..2 {
        let sql = ah_local_db::dialect::portable(
            db.pool(),
            &format!(
                "INSERT INTO sessions (id, task_id, status, started_at, org_id) \
                 VALUES (?, ?, 'completed', '2026-11-05T00:00:00Z', {org_param})"
            ),
        )
        .await
        .unwrap();
        sqlx::query(&sql)
            .bind(format!("{task}-s{n}"))
            .bind(task)
            .bind(org)
            .execute(db.pool())
            .await
            .unwrap();
    }
}

/// A user's sessions are the sessions of the tasks they created, with their
/// organizations; the local owner of a single-user installation also owns
/// the sessions of tasks with no recorded creator; nobody else does.
async fn owned_sessions(db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let other_org = uuid::Uuid::new_v4().to_string();
    task_with_sessions(db, &format!("t1-{suffix}"), Some(&alice), DEFAULT_TENANT_ID).await;
    task_with_sessions(db, &format!("t2-{suffix}"), None, DEFAULT_TENANT_ID).await;
    task_with_sessions(db, &format!("t3-{suffix}"), Some(&alice), &other_org).await;
    let session = |task: &str, n: u8, org: &str| BadgeOwnedSession {
        session_id: format!("{task}-{suffix}-s{n}"),
        org_id: org.to_string(),
    };
    let alices = vec![
        session("t1", 0, DEFAULT_TENANT_ID),
        session("t1", 1, DEFAULT_TENANT_ID),
        session("t3", 0, &other_org),
        session("t3", 1, &other_org),
    ];
    assert_eq!(
        ledger.owned_sessions(&alice, false).await.unwrap(),
        alices,
        "only the sessions of alice's tasks, in every organization"
    );
    assert!(ledger.owned_sessions(&user(), false).await.unwrap().is_empty());
    // The local owner: alice's sessions and the unattributed ones. Other
    // tests' unattributed sessions share the database, so look only at this
    // test's.
    let local: Vec<BadgeOwnedSession> = ledger
        .owned_sessions(&alice, true)
        .await
        .unwrap()
        .into_iter()
        .filter(|owned| owned.session_id.contains(&suffix))
        .collect();
    let mut expected = alices.clone();
    expected.extend([
        session("t2", 0, DEFAULT_TENANT_ID),
        session("t2", 1, DEFAULT_TENANT_ID),
    ]);
    expected.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    assert_eq!(
        local, expected,
        "the local owner also owns unattributed sessions"
    );
    let orgs = ledger.owner_org_ids(&alice, false).await.unwrap();
    let mut wanted = vec![DEFAULT_TENANT_ID.to_string(), other_org.clone()];
    wanted.sort();
    assert_eq!(orgs, wanted, "every organization alice's sessions ran in");

    // One session's owner, as the ledger write at recording ingest reads it:
    // its organization and its task's creator (none recorded for t2), and
    // nothing for a session without a row.
    let owned = |org: &str, creator: Option<&str>| {
        Some(BadgeSessionOwnership {
            org_id: org.to_string(),
            created_by_user_id: creator.map(str::to_string),
        })
    };
    let mut conn = db.pool().acquire().await.unwrap();
    for (task, expected) in [
        ("t1", owned(DEFAULT_TENANT_ID, Some(&alice))),
        ("t2", owned(DEFAULT_TENANT_ID, None)),
        ("t3", owned(&other_org, Some(&alice))),
        // No session row, no owner.
        ("no-such-task", None),
    ] {
        let session = format!("{task}-{suffix}-s1");
        assert_eq!(
            BadgeLedgerStore::session_owner_on(&mut conn, &session).await.unwrap(),
            expected,
            "{task}"
        );
    }
}

/// The stored request events of a badge owner's sessions, which a session's
/// finalization folds into the owner's open requests (§1 item 5, "Merges
/// observed in Git"): only the three request kinds, only of the owner's
/// sessions (the unattributed ones too for a single-user installation's
/// local owner), in session and sequence order, rows without a payload
/// skipped; and the read is answered by the partial index that holds the
/// request events alone, never by walking the owner's whole event log.
async fn owned_request_events(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let events = ah_local_db::SessionEventStore::new(db.pool());
    let alice = user();
    let bob = user();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    task_with_sessions(db, &format!("t1-{suffix}"), Some(&alice), DEFAULT_TENANT_ID).await;
    task_with_sessions(db, &format!("t2-{suffix}"), None, DEFAULT_TENANT_ID).await;
    task_with_sessions(db, &format!("t3-{suffix}"), Some(&bob), DEFAULT_TENANT_ID).await;
    let [opened, observed, base] = BADGE_REQUEST_EVENT_KINDS;
    let session = |task: &str, n: u8| format!("{task}-{suffix}-s{n}");
    // Each session's log, request events among others, in append order: a
    // stored event's kind and its payload, if any.
    type StoredEvent<'a> = (&'a str, Option<&'a str>);
    let logs: [(String, Vec<StoredEvent<'_>>); 5] = [
        (
            session("t1", 1),
            vec![
                ("status", Some("alice-s1-status")),
                (opened, Some("alice-s1-opened")),
                ("session_git_commit_attributed", Some("alice-s1-commit")),
                (observed, Some("alice-s1-observed")),
                (base, Some("alice-s1-base")),
                // A row without a payload carries nothing to fold.
                (opened, None),
            ],
        ),
        (
            session("t1", 0),
            vec![
                ("log", Some("alice-s0-log")),
                (opened, Some("alice-s0-opened")),
            ],
        ),
        (
            session("t2", 0),
            vec![(opened, Some("unattributed-opened"))],
        ),
        (session("t3", 0), vec![(opened, Some("bob-opened"))]),
        (session("t3", 1), vec![(observed, Some("bob-observed"))]),
    ];
    for (session_id, log) in &logs {
        for (kind, payload) in log {
            events.append(session_id, kind, *payload).await.unwrap();
        }
    }
    let read = |rows: Vec<ah_local_db::BadgeRequestEventPayload>| -> Vec<(String, String)> {
        rows.into_iter()
            .filter(|row| row.session_id.contains(&suffix))
            .map(|row| (row.session_id, row.payload))
            .collect()
    };
    let row = |session_id: String, payload: &str| (session_id, payload.to_string());
    let alices = vec![
        row(session("t1", 0), "alice-s0-opened"),
        row(session("t1", 1), "alice-s1-opened"),
        row(session("t1", 1), "alice-s1-observed"),
        row(session("t1", 1), "alice-s1-base"),
    ];
    assert_eq!(
        read(ledger.owned_request_event_payloads(&alice, false).await.unwrap()),
        alices,
        "alice's sessions' request events alone, in order"
    );
    let mut local = alices.clone();
    local.push(row(session("t2", 0), "unattributed-opened"));
    assert_eq!(
        read(ledger.owned_request_event_payloads(&alice, true).await.unwrap()),
        local,
        "the local owner's unattributed sessions too"
    );
    assert_eq!(
        read(ledger.owned_request_event_payloads(&bob, false).await.unwrap()),
        vec![
            row(session("t3", 0), "bob-opened"),
            row(session("t3", 1), "bob-observed"),
        ],
        "bob's alone"
    );
    assert!(
        ledger.owned_request_event_payloads(&user(), false).await.unwrap().is_empty(),
        "a user without sessions has none"
    );

    // The plan: the read reaches `session_events` through the partial index.
    // PostgreSQL weighs costs and may prefer a scan of tables this small, so
    // its plan is taken with sequential scans priced out: what is asserted is
    // that the index applies to the statement (its literal kinds prove the
    // index predicate), which a bound or misspelled kind list would break.
    let backend = format!("{:?}", db.backend());
    let postgres = db.backend() == ah_local_db::DatabaseBackend::Postgres;
    let mut tx = db.pool().begin().await.unwrap();
    if postgres {
        sqlx::query("SET LOCAL enable_seqscan = off").execute(&mut *tx).await.unwrap();
    }
    let statement = ah_local_db::dialect::portable_conn(&mut tx, &badge_owned_request_events_sql());
    let explain = if postgres {
        format!("EXPLAIN (COSTS OFF) {statement}")
    } else {
        format!("EXPLAIN QUERY PLAN {statement}")
    };
    let plan: Vec<String> = sqlx::query(&explain)
        .bind(alice.as_str())
        .bind(0_i64)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
        .iter()
        .map(|line| {
            use sqlx::Row as _;
            if postgres {
                line.try_get::<String, _>(0).unwrap()
            } else {
                line.try_get::<String, _>("detail").unwrap()
            }
        })
        .collect();
    tx.rollback().await.unwrap();
    log.record(format!("{backend} owner request events plan: {plan:#?}"));
    // The three-kind index of 20261119000200, not the two-kind one of
    // 20261119000100 that stays for older builds (its predicate is not
    // implied by this build's three-kind list, so it must never be chosen).
    let uses = |index: &str| {
        plan.iter().any(|line| {
            line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|word| word == index)
        })
    };
    assert!(
        uses("idx_session_events_badge_requests_v2"),
        "{backend}: the read searches idx_session_events_badge_requests_v2: {plan:#?}"
    );
    assert!(
        !uses("idx_session_events_badge_requests"),
        "{backend}: the read does not use the two-kind index: {plan:#?}"
    );
}

/// Beside each ledger row the ledger keeps one observation per observing
/// organization, and a materialization counts the row under the earliest
/// observation of an organization that feeds the badge, with that
/// observation's time and line counts (§2 "Organization of a row", badge
/// milestone M8). The choice follows the exclusions passed to the read, with
/// no further observation: an excluded organization's row comes back when it
/// is included again. A row only excluded organizations observed is left
/// out. An observation joins the row of a rebased form by its patch id, also
/// when the patch id reached the commit id only through another
/// organization's observation. A row an older build wrote without
/// observations counts under its own organization; one without an
/// organization counts once an organization observes it.
async fn ledger_organizations(log: &mut TestLog, db: &Database) {
    let ledger = BadgeLedgerStore::new(db.pool());
    let alice = user();
    let (org_a, org_b, org_c, org_d) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let none = BadgeOrgExclusions::default();
    let a_excluded = BadgeOrgExclusions::new([org_a.as_str()], []);
    let b_excluded = BadgeOrgExclusions::new([], [org_b.as_str()]);
    let excluding =
        |orgs: &[&String]| BadgeOrgExclusions::new(orgs.iter().map(|org| org.as_str()), []);
    let record = |org: &str, observation: BadgeCommitObservation| {
        let alice = alice.clone();
        let org = org.to_string();
        async move {
            BadgeLedgerStore::new(db.pool())
                .record_commit(
                    &BadgeObserver {
                        user_id: &alice,
                        org_id: &org,
                    },
                    &observation,
                )
                .await
                .unwrap()
        }
    };
    // Commit 1: A at 100 (1 line), then B at 200 (2 lines). Commit 2: A
    // alone. Commit 4 of repository b: A at 100 (3 lines), then its rebase
    // 5 in B at 300 (5 lines), which moves the row to 5.
    record(&org_a, commit("s1", 'a', '1', Some('1'), (1, 0), 100)).await;
    record(&org_b, commit("s2", 'a', '1', Some('1'), (2, 0), 200)).await;
    record(&org_a, commit("s1", 'a', '2', Some('2'), (1, 0), 100)).await;
    record(&org_a, commit("s1", 'b', '4', Some('4'), (3, 0), 100)).await;
    record(&org_b, commit("s2", 'b', '5', Some('4'), (5, 0), 300)).await;
    // Commit 6 of repository c: A (at 100, 7 lines) and B (at 150, 8 lines)
    // observe it before its patch id is known; C observes it with its patch
    // id at 200 (9 lines); D observes it without its patch id at 250 (11
    // lines); C's rebase 7 at 300 (10 lines) then moves the row to 7. Each
    // observation of 6 joins row 7 by the patch id C's observation gave the
    // id, whether it was recorded before C's or after.
    record(&org_a, commit("s1", 'c', '6', None, (7, 0), 100)).await;
    record(&org_b, commit("s2", 'c', '6', None, (8, 0), 150)).await;
    record(&org_c, commit("s3", 'c', '6', Some('6'), (9, 0), 200)).await;
    record(&org_d, commit("s4", 'c', '6', None, (11, 0), 250)).await;
    record(&org_c, commit("s3", 'c', '7', Some('6'), (10, 0), 300)).await;

    // (organization, time, lines added) of each counted row, by its id.
    let counted = |exclusions: BadgeOrgExclusions| {
        let alice = alice.clone();
        async move {
            let rows = BadgeLedgerStore::new(db.pool())
                .counted_commits(&alice, &exclusions)
                .await
                .unwrap();
            rows.into_iter()
                .map(|row| {
                    (
                        (row.repo_fingerprint, row.commit_sha),
                        (row.org_id.unwrap(), row.first_observed_at, row.lines_added),
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        }
    };
    let key = |repo: char, id: char| (hex(repo), sha(id));
    let all = counted(none.clone()).await;
    log.record(format!("counted, nothing excluded: {all:#?}"));
    assert_eq!(all.len(), 4, "one row per commit: {all:#?}");
    assert_eq!(all[&key('a', '1')], (org_a.clone(), 100, 1), "the earliest");
    assert_eq!(all[&key('a', '2')], (org_a.clone(), 100, 1));
    assert_eq!(
        all[&key('b', '5')],
        (org_a.clone(), 100, 3),
        "A's observation of the original id joins the rebased row by its patch id"
    );
    assert_eq!(all[&key('c', '7')], (org_a.clone(), 100, 7));
    let without_a = counted(a_excluded.clone()).await;
    log.record(format!("counted, A excluded: {without_a:#?}"));
    assert_eq!(
        without_a.len(),
        3,
        "commit 2, which only A saw, is left out"
    );
    assert_eq!(without_a[&key('a', '1')], (org_b.clone(), 200, 2), "B's");
    assert_eq!(without_a[&key('b', '5')], (org_b.clone(), 300, 5));
    assert_eq!(
        without_a[&key('c', '7')],
        (org_b.clone(), 150, 8),
        "B's patch-less observation of 6 gained C's patch id and joins row 7"
    );
    assert_eq!(
        counted(excluding(&[&org_a, &org_b, &org_c])).await[&key('c', '7')],
        (org_d.clone(), 250, 11),
        "an observation recorded without the patch id after it was known gains it too"
    );
    assert_eq!(
        counted(none.clone()).await,
        all,
        "including A again gives its rows back, with no further observation"
    );
    let without_b = counted(b_excluded.clone()).await;
    assert_eq!(without_b, all, "B was the earliest observer of no row");
    assert!(
        counted(excluding(&[&org_a, &org_b, &org_c, &org_d])).await.is_empty(),
        "no feeding organization observed any row"
    );
    // The stored rows keep the organization of their first observation.
    let stored = ledger.commits(&alice).await.unwrap();
    assert!(
        stored.iter().all(|row| row.org_id.as_deref() == Some(org_a.as_str())),
        "no observation moves a row: {stored:#?}"
    );

    // An excluded organization's observation is recorded as its own: a new
    // commit only C (excluded) observed is left out, and counts once C is
    // included.
    let c_excluded = excluding(&[&org_c]);
    record(&org_c, commit("s5", 'd', '8', Some('8'), (4, 0), 500)).await;
    assert!(!counted(c_excluded.clone()).await.contains_key(&key('d', '8')));
    assert_eq!(
        counted(none.clone()).await[&key('d', '8')],
        (org_c.clone(), 500, 4)
    );

    // A row an older build wrote: commit 2 without observations counts under
    // its own organization; without an organization too, it counts nowhere
    // until an organization observes it.
    let forget = |sql: &'static str| {
        let alice = alice.clone();
        async move {
            let sql = ah_local_db::dialect::portable(db.pool(), sql).await.unwrap();
            sqlx::query(&sql).bind(&alice).bind(sha('2')).execute(db.pool()).await.unwrap();
        }
    };
    forget("DELETE FROM badge_commit_org_observations WHERE user_id = ? AND commit_sha = ?").await;
    assert_eq!(
        counted(none.clone()).await[&key('a', '2')],
        (org_a.clone(), 100, 1),
        "the row's own organization stands for its observation"
    );
    assert!(!counted(a_excluded.clone()).await.contains_key(&key('a', '2')));
    forget(
        "UPDATE badge_attributed_commits SET org_id = NULL WHERE user_id = ? AND commit_sha = ?",
    )
    .await;
    assert!(!counted(none.clone()).await.contains_key(&key('a', '2')));
    record(&org_b, commit("s4", 'a', '2', Some('2'), (1, 0), 400)).await;
    assert_eq!(
        counted(none.clone()).await[&key('a', '2')],
        (org_b.clone(), 400, 1)
    );

    // Requests: 1 opened in A at 100 and updated in B at 200; 2 opened in A
    // alone; an update of 3, which no session opened, records nothing.
    let request_by = |org: &str, observation| {
        let alice = alice.clone();
        let org = org.to_string();
        async move {
            BadgeLedgerStore::new(db.pool())
                .record_pull_request(
                    &BadgeObserver {
                        user_id: &alice,
                        org_id: &org,
                    },
                    &observation,
                )
                .await
                .unwrap()
        }
    };
    use BadgePullRequestAction::{Opened, Updated};
    request_by(&org_a, request("s1", 1, Opened, Some('1'), 100)).await;
    request_by(&org_b, request("s2", 1, Updated, Some('2'), 200)).await;
    request_by(&org_a, request("s1", 2, Opened, Some('1'), 100)).await;
    assert_eq!(
        request_by(&org_b, request("s2", 3, Updated, Some('3'), 300)).await,
        PullRequestLedgerOutcome::Ignored
    );
    let requests_under = |exclusions: BadgeOrgExclusions| {
        let alice = alice.clone();
        async move {
            BadgeLedgerStore::new(db.pool())
                .counted_pull_requests(&alice, &exclusions)
                .await
                .unwrap()
                .into_iter()
                .map(|row| (row.pr_number, row.org_id.unwrap()))
                .collect::<Vec<_>>()
        }
    };
    let requests = requests_under(none.clone()).await;
    log.record(format!("counted requests: {requests:?}"));
    assert_eq!(requests, vec![(1, org_a.clone()), (2, org_a.clone())]);
    assert_eq!(
        requests_under(a_excluded.clone()).await,
        vec![(1, org_b.clone())],
        "request 1 counts under B, request 2 (only A's) not at all"
    );
    assert_eq!(requests_under(none.clone()).await, requests);
    let stored = ledger.pull_requests(&alice).await.unwrap();
    assert_eq!(
        stored[0].latest_head_sha,
        Some(sha('2')),
        "B's update moved the head"
    );
    assert_eq!(
        stored[0].org_id,
        Some(org_a.clone()),
        "and not the organization"
    );

    // Every organization that observed a row is one the ledger can count
    // under.
    let orgs = ledger.ledger_org_ids(&alice).await.unwrap();
    for org in [&org_a, &org_b, &org_c, &org_d] {
        assert!(orgs.contains(org), "{org} in {orgs:?}");
    }
}

/// An organization's opt-out defaults off, round-trips, lists the
/// organizations that opted out, and drops every user's materialized rollup
/// in the same transaction. A user's hidden organizations round-trip
/// normalized (trimmed, sorted, deduplicated).
async fn organization_settings(db: &Database) {
    let orgs = BadgeOrgSettingsStore::new(db.pool());
    let rollups = BadgeUserRollupStore::new(db.pool());
    let configs = TelemetryBadgeConfigStore::new(db.pool());
    let org = uuid::Uuid::new_v4().to_string();
    assert!(!orgs.opted_out(&org).await.unwrap(), "default: takes part");
    let (alice, bob) = (user(), user());
    let materialized = MaterializedBadgeRollup {
        bucket_start: 300,
        config_revision: 0,
        rollup: "{}".to_string(),
    };
    rollups.put(&alice, &materialized).await.unwrap();
    rollups.put(&bob, &materialized).await.unwrap();
    orgs.save(&org, true).await.unwrap();
    assert!(orgs.opted_out(&org).await.unwrap());
    assert!(orgs.opted_out_org_ids().await.unwrap().contains(&org));
    assert_eq!(rollups.get(&alice).await.unwrap(), None, "invalidated");
    assert_eq!(rollups.get(&bob).await.unwrap(), None, "every user's");
    orgs.save(&org, false).await.unwrap();
    assert!(!orgs.opted_out(&org).await.unwrap());
    assert!(!orgs.opted_out_org_ids().await.unwrap().contains(&org));
    assert!(
        orgs.save("  ", true).await.is_err(),
        "an organization is required"
    );

    let config = TelemetryBadgeConfig {
        hidden_org_ids: vec![" b ".into(), "a".into(), String::new(), "b".into()],
        ..TelemetryBadgeConfig::default()
    };
    configs.save(&alice, &config).await.unwrap();
    assert_eq!(
        configs.get(&alice).await.unwrap().config.hidden_org_ids,
        vec!["a".to_string(), "b".to_string()]
    );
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
            BadgeLedgerStore::new(db.pool()).record_commit(&by(&alice), &observation).await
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
    rebased_away_without_patch_id(log, db).await;
    message_digests(log, db).await;
    concurrent_commit_writers(log, db).await;
    request_ledger(log, db).await;
    forge_merge_confirmation(log, db).await;
    merge_observation(log, db).await;
    owned_sessions(db).await;
    owned_request_events(log, db).await;
    ledger_organizations(log, db).await;
    organization_settings(db).await;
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
