// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EP17: the workspace event feed's log, its per-subscriber checkpoints and
//! its session producer (`specs/Coordinator-Agent.md` § "What it is fed").
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! (closed and reopened to stand for a restart) and on PostgreSQL.
//! PostgreSQL is mandatory (`DATABASE_URL`, provided by the `just test-*`
//! recipes' ephemeral cluster): its absence fails the test rather than
//! skipping half of it. The PostgreSQL half runs on the migrated schema
//! without the hosted floor `ah-migrate` converges, so the store's plain pool
//! transactions need no signed organization context. Each test uses fresh
//! workspace identities, so tests sharing the cluster's database never see
//! each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::workspace_feed::{self, kinds};
use ah_local_db::{
    Database, FeedAppendOutcome, FeedArtifact, FeedClass, NewFeedEvent, PoolConfig, PostgresConfig,
    SessionEventStore, SessionNotification, SslMode, WorkspaceFeedStore,
};
use std::path::Path;
use test_log::TestLog;

fn uid() -> String {
    format!("ws_{}", uuid::Uuid::new_v4().simple())
        .to_uppercase()
        .replacen("WS_", "ws_", 1)
}

fn commit_event(n: usize) -> NewFeedEvent {
    NewFeedEvent {
        class: FeedClass::VersionControl,
        kind: kinds::COMMIT.to_string(),
        artifact: FeedArtifact {
            repository: Some("product".into()),
            commit_sha: Some(format!("{n:040x}")),
            ..FeedArtifact::default()
        },
        payload: None,
        dedup_key: format!("commit:product:{n}"),
        observed_at: None,
    }
}

async fn open_sqlite(path: &Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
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

fn seqs(events: &[ah_local_db::FeedEvent]) -> Vec<i64> {
    events.iter().map(|event| event.seq).collect()
}

/// Phase one of the checkpoint scenario: append five events, let subscriber A
/// acknowledge three and subscriber B one.
async fn checkpoint_before_restart(log: &mut TestLog, db: &Database, workspace: &str) {
    let store = WorkspaceFeedStore::new(db.pool());
    let events: Vec<NewFeedEvent> = (1..=5).map(commit_event).collect();
    let appended = store.append("org", workspace, &events).await.expect("append");
    log.record(format!("appended {appended:?}"));
    assert_eq!(
        appended,
        (1..=5).map(FeedAppendOutcome::Appended).collect::<Vec<_>>(),
        "vacuity: five events are in the log"
    );
    assert_eq!(
        seqs(&store.unacknowledged("org", workspace, "a", 100).await.unwrap()),
        vec![1, 2, 3, 4, 5]
    );
    assert_eq!(
        store.acknowledge("org", workspace, "a", 3).await.unwrap(),
        3
    );
    assert_eq!(
        store.acknowledge("org", workspace, "b", 1).await.unwrap(),
        1
    );
}

/// Phase two, after the database was reopened: each subscriber receives
/// exactly what it did not acknowledge, and the checkpoints stay independent.
async fn checkpoint_after_restart(log: &mut TestLog, db: &Database, workspace: &str) {
    let store = WorkspaceFeedStore::new(db.pool());
    let a = store.unacknowledged("org", workspace, "a", 100).await.expect("a replays");
    let b = store.unacknowledged("org", workspace, "b", 100).await.expect("b replays");
    log.record(format!("after restart: a={:?} b={:?}", seqs(&a), seqs(&b)));
    assert_eq!(
        seqs(&a),
        vec![4, 5],
        "A receives exactly its unacknowledged events"
    );
    assert_eq!(seqs(&b), vec![2, 3, 4, 5], "B keeps its own checkpoint");
    assert_eq!(a[0].dedup_key, "commit:product:4");
    assert_eq!(
        a[0].artifact.commit_sha.as_deref(),
        Some(format!("{:040x}", 4).as_str())
    );
    assert_eq!(a[0].class, FeedClass::VersionControl);
    // A new subscriber starts from the beginning of the log.
    assert_eq!(
        seqs(&store.unacknowledged("org", workspace, "c", 100).await.unwrap()),
        vec![1, 2, 3, 4, 5]
    );
    // Acknowledging A to the head leaves it caught up while B is not; an
    // event appended later reaches both.
    assert_eq!(
        store.acknowledge("org", workspace, "a", 5).await.unwrap(),
        5
    );
    assert!(store.unacknowledged("org", workspace, "a", 100).await.unwrap().is_empty());
    store.append("org", workspace, &[commit_event(6)]).await.expect("append later");
    assert_eq!(
        seqs(&store.unacknowledged("org", workspace, "a", 100).await.unwrap()),
        vec![6]
    );
    assert_eq!(
        seqs(&store.unacknowledged("org", workspace, "b", 100).await.unwrap()),
        vec![2, 3, 4, 5, 6]
    );
    // Negative control: an acknowledgement past the head is refused and moves
    // nothing, and one below the checkpoint does not move it back.
    assert!(store.acknowledge("org", workspace, "b", 7).await.is_err());
    assert_eq!(
        store.acknowledge("org", workspace, "a", 2).await.unwrap(),
        5
    );
    assert_eq!(store.checkpoint("org", workspace, "b").await.unwrap(), 1);
}

/// A subscriber that acknowledges part of the log and restarts receives exactly
/// the unacknowledged events; two subscribers keep independent checkpoints.
/// Both backends; the restart closes and reopens the database.
#[tokio::test]
async fn e2e_feed_checkpoint_replay() {
    let mut log = TestLog::new("e2e_feed_checkpoint_replay");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("feed.sqlite");
    let workspace = uid();

    let sqlite = open_sqlite(&path).await;
    checkpoint_before_restart(&mut log, &sqlite, &workspace).await;
    sqlite.close().await;
    let sqlite = open_sqlite(&path).await;
    checkpoint_after_restart(&mut log, &sqlite, &workspace).await;
    sqlite.close().await;

    let workspace = uid();
    let pg = open_postgres().await;
    checkpoint_before_restart(&mut log, &pg, &workspace).await;
    pg.close().await;
    let pg = open_postgres().await;
    checkpoint_after_restart(&mut log, &pg, &workspace).await;
    pg.close().await;
}

/// Insert a session row recording `workspace` (and, for PostgreSQL, the
/// organization it references).
async fn seed_session(
    db: &Database,
    backend: &str,
    org: &str,
    session: &str,
    workspace: Option<&str>,
) {
    if backend == "postgres" {
        sqlx::query(&format!(
            "INSERT INTO orgs (id, name, slug) VALUES ('{org}', 'ep17', 'ep17-{org}') \
             ON CONFLICT (id) DO NOTHING"
        ))
        .execute(db.pool())
        .await
        .expect("organization row");
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, org_id, workspace_uid) \
             VALUES ($1, 'running', '2026-10-14T00:00:00.000Z', CAST($2 AS uuid), $3)",
        )
        .bind(session)
        .bind(org)
        .bind(workspace)
        .execute(db.pool())
        .await
        .expect("session row");
    } else {
        sqlx::query(
            "INSERT INTO sessions (id, status, started_at, org_id, workspace_uid) \
             VALUES (?, 'running', '2026-10-14T00:00:00.000Z', ?, ?)",
        )
        .bind(session)
        .bind(org)
        .bind(workspace)
        .execute(db.pool())
        .await
        .expect("session row");
    }
}

async fn session_producer_scenario(log: &mut TestLog, db: &Database, backend: &str) {
    let org = format!("00000000-0000-4000-8000-{:012x}", rand_suffix());
    let workspace = uid();
    let session = format!("ses-{}", uuid::Uuid::new_v4());
    let elsewhere = format!("ses-{}", uuid::Uuid::new_v4());
    seed_session(db, backend, &org, &session, Some(&workspace)).await;
    seed_session(db, backend, &org, &elsewhere, None).await;

    let events = SessionEventStore::new(db.pool());
    events
        .append(
            &session,
            "session_started",
            Some(r#"{"type":"session_started","timestamp":1}"#),
        )
        .await
        .unwrap();
    events
        .append(&session, "log", Some(r#"{"type":"log","message":"hi"}"#))
        .await
        .unwrap();
    events
        .append(
            &session,
            "session_ended",
            Some(r#"{"type":"session_ended","outcome":"completed","timestamp":2}"#),
        )
        .await
        .unwrap();
    // Negative control: a session without a workspace reaches no log.
    events
        .append(
            &elsewhere,
            "session_started",
            Some(r#"{"type":"session_started","timestamp":1}"#),
        )
        .await
        .unwrap();

    let store = WorkspaceFeedStore::new(db.pool());
    let feed = store.read_after(&org, &workspace, 0, 100).await.expect("read");
    log.record(format!("{backend}: {feed:?}"));
    let kinds: Vec<&str> = feed.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![kinds::SESSION_STARTED, kinds::SESSION_ENDED],
        "{backend}"
    );
    assert!(feed.iter().all(|event| event.class == FeedClass::Session));
    assert!(
        feed.iter()
            .all(|event| event.artifact.session_id.as_deref() == Some(session.as_str()))
    );
    assert!(feed.iter().all(|event| event.org_id == org));
    assert_eq!(
        feed[1].payload.as_ref().and_then(|p| p.get("outcome")).and_then(|o| o.as_str()),
        Some("completed")
    );
    assert_eq!(feed[0].dedup_key, format!("session-event:{session}:1"));

    // The notification channel's session kinds reach the same log, once.
    let notification = SessionNotification {
        org_id: &org,
        recipient_session: &session,
        event_id: 7,
        kind: "session.finished",
        summary: "review finished: succeeded",
        subject: Some("run-1"),
        observed_at: "2026-10-14T00:00:01.000Z",
    };
    let first = workspace_feed::record_session_notification(db.pool(), &notification)
        .await
        .unwrap();
    let again = workspace_feed::record_session_notification(db.pool(), &notification)
        .await
        .unwrap();
    assert_eq!(first, Some(FeedAppendOutcome::Appended(3)), "{backend}");
    assert_eq!(again, Some(FeedAppendOutcome::Duplicate), "{backend}");
    let other_kind = SessionNotification {
        kind: "issue.confirmed",
        ..notification.clone()
    };
    assert_eq!(
        workspace_feed::record_session_notification(db.pool(), &other_kind)
            .await
            .unwrap(),
        None
    );
    let feed = store.read_after(&org, &workspace, 2, 100).await.expect("read");
    assert_eq!(feed.len(), 1);
    assert_eq!(feed[0].kind, "session.finished");
    assert_eq!(feed[0].artifact.session_id.as_deref(), Some("run-1"));
}

fn rand_suffix() -> u64 {
    u64::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..8].try_into().unwrap()) & 0xffff_ffff_ffff
}

/// The session producer records lifecycle kinds of `session_events` in the
/// recording transaction, skips other kinds and sessions without a workspace,
/// and mirrors the notification channel's session kinds once.
#[tokio::test]
async fn session_events_reach_their_workspace_log_on_both_backends() {
    let mut log = TestLog::new("session_events_reach_their_workspace_log");
    let sqlite = Database::open_in_memory().await.expect("sqlite");
    session_producer_scenario(&mut log, &sqlite, "sqlite").await;
    sqlite.close().await;
    let pg = open_postgres().await;
    session_producer_scenario(&mut log, &pg, "postgres").await;
    pg.close().await;
}

/// Concurrent appenders to one workspace never collide and leave a gap-free
/// order (the append lock), on PostgreSQL where writers truly interleave.
#[tokio::test]
async fn concurrent_appends_keep_a_gap_free_workspace_order() {
    let mut log = TestLog::new("concurrent_appends_keep_a_gap_free_workspace_order");
    let pg = std::sync::Arc::new(open_postgres().await);
    let workspace = uid();
    let mut tasks = Vec::new();
    for writer in 0..8usize {
        let pg = pg.clone();
        let workspace = workspace.clone();
        tasks.push(tokio::spawn(async move {
            let store = WorkspaceFeedStore::new(pg.pool());
            for n in 0..10usize {
                store
                    .append("org", &workspace, &[commit_event(writer * 100 + n)])
                    .await
                    .expect("append");
            }
        }));
    }
    for task in tasks {
        task.await.expect("writer");
    }
    let events = WorkspaceFeedStore::new(pg.pool())
        .read_after("org", &workspace, 0, 1000)
        .await
        .unwrap();
    log.record(format!("{} events", events.len()));
    assert_eq!(seqs(&events), (1..=80).collect::<Vec<_>>());
}

async fn feed_failure_scenario(log: &mut TestLog, db: &Database, backend: &str) {
    let org = format!("00000000-0000-4000-8000-{:012x}", rand_suffix());
    let workspace = uid();
    let session = format!("ses-{}", uuid::Uuid::new_v4());
    seed_session(db, backend, &org, &session, Some(&workspace)).await;
    // The feed refuses every row of this workspace, as a database role without
    // the feed's grants would.
    let reject = if backend == "postgres" {
        vec![format!(
            "CREATE FUNCTION reject_feed_{suffix}() RETURNS trigger LANGUAGE plpgsql AS $$ \
                 BEGIN IF NEW.workspace_uid = '{workspace}' THEN RAISE EXCEPTION 'denied'; END IF; \
                 RETURN NEW; END; $$",
            suffix = rand_suffix()
        )]
    } else {
        vec![format!(
            "CREATE TRIGGER reject_feed BEFORE INSERT ON workspace_feed_events \
             WHEN NEW.workspace_uid = '{workspace}' BEGIN SELECT RAISE(ABORT, 'denied'); END"
        )]
    };
    for statement in &reject {
        sqlx::query(statement).execute(db.pool()).await.expect("install the refusal");
    }
    if backend == "postgres" {
        let function = reject[0]
            .split_whitespace()
            .nth(2)
            .and_then(|name| name.strip_suffix("()"))
            .expect("function name")
            .to_string();
        sqlx::query(&format!(
            "CREATE TRIGGER {function} BEFORE INSERT ON workspace_feed_events \
             FOR EACH ROW EXECUTE FUNCTION {function}()"
        ))
        .execute(db.pool())
        .await
        .expect("trigger");
    }

    let events = SessionEventStore::new(db.pool());
    let seq = events
        .append(
            &session,
            "session_started",
            Some(r#"{"type":"session_started","timestamp":1}"#),
        )
        .await
        .expect("the session event is recorded although the feed refuses it");
    let stored = events.read_after(&session, 0).await.expect("read the session stream");
    log.record(format!("{backend}: seq={seq} stored={stored:?}"));
    assert_eq!(
        stored.len(),
        1,
        "{backend}: the session's own stream keeps the event"
    );
    assert!(
        WorkspaceFeedStore::new(db.pool())
            .read_after(&org, &workspace, 0, 10)
            .await
            .unwrap()
            .is_empty(),
        "{backend}: vacuity — the refusal really refused the feed row"
    );
}

/// A feed that cannot be written never costs a session its event: the mirror
/// runs in a savepoint that is rolled back, on both backends.
#[tokio::test]
async fn a_refused_feed_row_never_loses_the_session_event() {
    let mut log = TestLog::new("a_refused_feed_row_never_loses_the_session_event");
    let sqlite = Database::open_in_memory().await.expect("sqlite");
    feed_failure_scenario(&mut log, &sqlite, "sqlite").await;
    sqlite.close().await;
    let pg = open_postgres().await;
    feed_failure_scenario(&mut log, &pg, "postgres").await;
    pg.close().await;
}

/// The organization is part of every feed key (migration
/// `20261015000002_workspace_feed_org_keys`): two organizations that name the
/// same workspace identity keep apart logs, positions, dedup keys,
/// checkpoints, baselines and branch tips, as a login that sees both (SQLite,
/// the hosted background login) reads them.
async fn organizations_keep_apart(log: &mut TestLog, db: &Database, backend: &str) {
    use ah_local_db::{RefMove, RefUpdateOutcome};
    use std::collections::BTreeMap;
    let store = WorkspaceFeedStore::new(db.pool());
    let workspace = uid();
    let (a, b) = ("org-a", "org-b");
    // The same fact under the same workspace identity, in each organization.
    let first = store.append(a, &workspace, &[commit_event(1)]).await.unwrap();
    let other = store.append(b, &workspace, &[commit_event(1)]).await.unwrap();
    let replay = store.append(a, &workspace, &[commit_event(1)]).await.unwrap();
    let next = store.append(a, &workspace, &[commit_event(2)]).await.unwrap();
    log.record(format!(
        "{backend}: {first:?} {other:?} {replay:?} {next:?}"
    ));
    assert_eq!(first, vec![FeedAppendOutcome::Appended(1)], "{backend}");
    assert_eq!(
        other,
        vec![FeedAppendOutcome::Appended(1)],
        "{backend}: another organization's fact is not a duplicate and takes its own position"
    );
    assert_eq!(replay, vec![FeedAppendOutcome::Duplicate], "{backend}");
    assert_eq!(next, vec![FeedAppendOutcome::Appended(2)], "{backend}");
    assert_eq!(store.head(a, &workspace).await.unwrap(), 2, "{backend}");
    assert_eq!(store.head(b, &workspace).await.unwrap(), 1, "{backend}");
    let a_log = store.read_after(a, &workspace, 0, 10).await.unwrap();
    assert!(
        a_log.iter().all(|event| event.org_id == a),
        "{backend}: {a_log:?}"
    );
    assert_eq!(seqs(&a_log), vec![1, 2], "{backend}");
    let keys = vec![
        "commit:product:1".to_string(),
        "commit:product:2".to_string(),
    ];
    assert_eq!(
        store.recorded_keys(b, &workspace, &keys).await.unwrap().len(),
        1,
        "{backend}: B sees only its own dedup key"
    );

    // Checkpoints.
    assert_eq!(store.acknowledge(a, &workspace, "sub", 2).await.unwrap(), 2);
    assert_eq!(
        store.checkpoint(b, &workspace, "sub").await.unwrap(),
        0,
        "{backend}"
    );
    assert!(
        store.acknowledge(b, &workspace, "sub", 2).await.is_err(),
        "{backend}: B cannot acknowledge past its own head"
    );

    // Baselines and branch tips.
    let tips = |sha: &str| BTreeMap::from([("main".to_string(), sha.to_string())]);
    assert!(store.record_baseline(a, &workspace, "repo", "url", &tips("a1")).await.unwrap());
    assert!(
        store.record_baseline(b, &workspace, "repo", "url", &tips("b1")).await.unwrap(),
        "{backend}: B's baseline is its own, not a repeat of A's"
    );
    let moved = store
        .record_ref_update(
            a,
            &workspace,
            &RefMove {
                repository: "repo",
                ref_name: "main",
                expected: Some("a1"),
                new: Some("a2"),
            },
            &[],
        )
        .await
        .unwrap();
    assert_eq!(moved, RefUpdateOutcome::Applied(Vec::new()), "{backend}");
    assert_eq!(
        store.ref_tips(a, &workspace, "repo").await.unwrap(),
        tips("a2")
    );
    assert_eq!(
        store.ref_tips(b, &workspace, "repo").await.unwrap(),
        tips("b1"),
        "{backend}: A's update leaves B's tip"
    );
}

/// Two organizations naming one workspace identity never share a key of the
/// feed, on both backends.
#[tokio::test]
async fn feed_keys_are_per_organization() {
    let mut log = TestLog::new("feed_keys_are_per_organization");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("feed.sqlite")).await;
    organizations_keep_apart(&mut log, &sqlite, "sqlite").await;
    sqlite.close().await;
    let pg = open_postgres().await;
    organizations_keep_apart(&mut log, &pg, "postgres").await;
    pg.close().await;
}
