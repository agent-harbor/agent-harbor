// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1: the repository state fetcher's model
//! (`specs/Repository-State-Fetcher.md` § "The published model").
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL (`DATABASE_URL`, provided by the `just test-*` recipes'
//! ephemeral cluster; its absence fails the test rather than skipping half of
//! it). The PostgreSQL half runs without the hosted floor `ah-migrate`
//! converges, so the store's plain pool transactions need no signed
//! organization context. Each test uses a fresh organization id.

#[path = "support/test_log.rs"]
mod test_log;

use std::collections::BTreeMap;

use ah_local_db::{
    BackoffSettings, CheckoutRemote, Database, MirrorKind, PoolConfig, PostgresConfig,
    RemoteRegistration, RemoteState, RemoteTier, RepositoryFetcherStore, RoundOutcome, SslMode,
    backoff_secs,
};
use test_log::TestLog;

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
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

fn tips(pairs: &[(&str, char)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(branch, c)| (branch.to_string(), c.to_string().repeat(40)))
        .collect()
}

fn success(default: Option<&str>, pairs: &[(&str, char)]) -> RoundOutcome {
    RoundOutcome::Success {
        default_branch: default.map(str::to_string),
        tips: tips(pairs),
        fetch_url: Some("https://forge.test/acme/widget.git".into()),
        next_due_in_secs: 300,
    }
}

async fn exercise(log: &mut TestLog, db: &Database) {
    let org = format!("org-{}", uuid::Uuid::new_v4().simple());
    let store = RepositoryFetcherStore::new(db.pool());
    let urls = vec!["https://forge.test/acme/widget.git".to_string()];
    let registration = RemoteRegistration {
        remote_id: "00aa",
        canonical_remote: Some("forge.test/acme/widget"),
        display_url: "https://forge.test/acme/widget.git",
        fetch_urls: &urls,
        mirror_kind: MirrorKind::Daemon,
        tier: RemoteTier::Active,
    };
    let registered = store.register_remote(&org, &registration).await.expect("register");
    assert_eq!(registered.state, RemoteState::Pending);
    assert_eq!(registered.generation, 0);
    // Registering again keeps the record.
    store.register_remote(&org, &registration).await.expect("register again");

    let first = store.record_round(&org, "00aa", &success(Some("main"), &[("main", 'a')])).await;
    let first = first.expect("first round");
    log.record(format!("first: {first:?}"));
    assert!(first.model_changed());
    assert_eq!(first.record.generation, 1);
    assert_eq!(first.state, Some((RemoteState::Pending, RemoteState::Ok)));
    assert_eq!(first.record.default_tip, Some("a".repeat(40)));

    // One round: a branch created, one moved, the default changed.
    let second = store
        .record_round(
            &org,
            "00aa",
            &success(Some("dev"), &[("main", 'b'), ("dev", 'c')]),
        )
        .await
        .expect("second round");
    assert_eq!(second.record.generation, 2, "one increment per round");
    assert_eq!(second.branches.len(), 2);
    assert_eq!(
        second.default_branch,
        Some((Some("main".into()), Some("dev".into())))
    );
    assert_eq!(second.record.default_tip, Some("c".repeat(40)));

    // An unchanged round changes nothing but confirmed_at.
    let same = store
        .record_round(
            &org,
            "00aa",
            &success(Some("dev"), &[("main", 'b'), ("dev", 'c')]),
        )
        .await
        .expect("unchanged round");
    assert!(!same.model_changed() && same.state.is_none());
    assert_eq!(same.record.generation, 2);
    assert_eq!(same.record.changed_at, second.record.changed_at);

    // A failure keeps the model, counts, and backs off.
    let failure = RoundOutcome::Failure {
        state: RemoteState::AuthRequired,
        error: "could not read Username".into(),
        backoff: BackoffSettings {
            interval_secs: 300,
            max_backoff_secs: 3600,
            straight_to_max: true,
        },
    };
    let failed = store.record_round(&org, "00aa", &failure).await.expect("failure");
    assert_eq!(
        failed.state,
        Some((RemoteState::Ok, RemoteState::AuthRequired))
    );
    assert_eq!(failed.record.consecutive_failures, 1);
    assert_eq!(failed.record.generation, 2);
    assert_eq!(
        store.branches(&org, "00aa").await.expect("branches").len(),
        2
    );

    // A deletion removes the branch's row.
    let deleted = store
        .record_round(&org, "00aa", &success(Some("dev"), &[("dev", 'c')]))
        .await
        .expect("deletion");
    assert_eq!(deleted.record.consecutive_failures, 0);
    assert_eq!(deleted.branches[0].new, None);
    assert_eq!(
        store.branches(&org, "00aa").await.expect("branches").len(),
        1
    );

    // Mappings, lookups and retirement.
    store
        .map_checkout_remote(
            &org,
            &CheckoutRemote {
                checkout_path: "/ws/widget".into(),
                remote_name: "origin".into(),
                remote_id: "00aa".into(),
                workspace_root: Some("/ws".into()),
                workspace_id: None,
                last_seen_at: String::new(),
            },
        )
        .await
        .expect("map");
    assert_eq!(
        store.remote_for_checkout(&org, "/ws/widget", "origin").await.expect("lookup"),
        Some("00aa".into())
    );
    assert_eq!(
        store.by_canonical(&org, "forge.test/acme/widget").await.expect("by").len(),
        1
    );
    assert!(
        store.record_round(&org, "ffff", &failure).await.is_err(),
        "unknown remote"
    );
    assert!(store.delete_remote(&org, "00aa").await.expect("delete"));
    assert!(store.remote(&org, "00aa").await.expect("read").is_none());
    assert!(store.checkouts_of_remote(&org, "00aa").await.expect("maps").is_empty());
    assert!(store.branches(&org, "00aa").await.expect("branches").is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repository_fetcher_store_records_rounds_on_both_backends() {
    let mut log = TestLog::new("repository_fetcher_store_records_rounds_on_both_backends");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("db.sqlite"), &PoolConfig::default())
        .await
        .expect("sqlite");
    exercise(&mut log, &sqlite).await;
    exercise(&mut log, &open_postgres().await).await;
}

#[test]
fn backoff_doubles_up_to_the_maximum() {
    let settings = BackoffSettings {
        interval_secs: 300,
        max_backoff_secs: 3600,
        straight_to_max: false,
    };
    let delays: Vec<i64> = (1..=6).map(|failures| backoff_secs(failures, &settings)).collect();
    assert_eq!(delays, [300, 600, 1200, 2400, 3600, 3600]);
    assert_eq!(backoff_secs(i64::MAX, &settings), 3600);
    let straight = BackoffSettings {
        straight_to_max: true,
        ..settings
    };
    assert_eq!(backoff_secs(1, &straight), 3600);
}
