// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1 and VAM-M3: the VCS activity metrics commit cache, last report and
//! author registry (`specs/VCS-Activity-Metrics.md` § "Computation and cost"
//! and § "The registry"; migrations `20261126001300_vcs_activity_metrics` and
//! `20261127000100_vcs_activity_authors`).
//!
//! # Mocks
//!
//! None. The test runs against the real migrated schema, on a SQLite file and
//! on PostgreSQL (`DATABASE_URL`, provided by the `just test-*` recipes'
//! ephemeral cluster; its absence fails the test rather than skipping half of
//! it), as `tests/repository_fetcher.rs` does. Each run uses a fresh
//! organization id.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SslMode, VcsActivityCommit, VcsActivityStore,
    VcsAuthorFeatureRecord, VcsAuthorRecord, VcsAuthorStore,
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

fn commit(org: &str, id: char, author_date: i64, reached: i64) -> VcsActivityCommit {
    VcsActivityCommit {
        org_id: org.to_string(),
        commit_id: id.to_string().repeat(40),
        file_type_map: 1,
        counting_rules: 1,
        author_name: "Alice".into(),
        author_email: "alice@example.com".into(),
        author_date,
        parents: 1,
        patch_id_sha256: Some("p".repeat(64)),
        message_digest_sha256: None,
        lines: serde_json::json!({"rust": {"added": 3, "removed": 0, "edited": 1}}),
        skipped: None,
        cached_at: reached,
        last_reached_at: reached,
        signing_key_kind: (id == 'a').then(|| "ssh_key".to_string()),
        signing_key: (id == 'a').then(|| format!("SHA256:{}", "k".repeat(43))),
    }
}

async fn exercise(log: &mut TestLog, db: &Database) {
    let org = format!("org-{}", uuid::Uuid::new_v4().simple());
    let store = VcsActivityStore::new(db.pool());
    let now = 2_000_000_000;
    let rows = vec![
        commit(&org, 'a', now - 100, now),
        commit(&org, 'b', now - 95 * 86_400, now),
        commit(&org, 'c', now - 200, now - 8 * 86_400),
    ];
    store.upsert_commits(&rows).await.expect("upsert");
    assert_eq!(store.commits(&org).await.expect("read"), rows);
    // An upsert replaces the row.
    let mut changed = rows[0].clone();
    changed.skipped = Some("diff_too_large".into());
    changed.lines = serde_json::json!({});
    store
        .upsert_commits(std::slice::from_ref(&changed))
        .await
        .expect("upsert again");
    assert_eq!(store.commits(&org).await.expect("read")[0], changed);
    // Reaching `c` again keeps it; `b` left the horizon.
    store.mark_reached(&org, &[rows[2].commit_id.clone()], now).await.expect("mark");
    let pruned = store.prune(now - 91 * 86_400, now - 7 * 86_400).await.expect("prune");
    log.record(format!("pruned {pruned}"));
    let kept: Vec<String> = store
        .commits(&org)
        .await
        .expect("read")
        .into_iter()
        .map(|row| row.commit_id)
        .collect();
    assert_eq!(kept, vec!["a".repeat(40), "c".repeat(40)]);

    let report = serde_json::json!({"computed_at": now, "series": []});
    store.store_report(now, &report).await.expect("store");
    store.store_report(now + 1, &report).await.expect("replace");
    assert_eq!(
        store.report().await.expect("report"),
        Some((now + 1, report))
    );
}

/// The registry's stored sources: authors upserted (the first creation time
/// kept), a feature linked, moved to another author and unlinked, and a
/// stored row outside the spec's kinds and sources refused by the schema.
async fn exercise_registry(db: &Database) {
    let store = VcsAuthorStore::new(db.pool());
    let run = uuid::Uuid::new_v4().simple().to_string();
    let alice = format!("alice-{}", &run[..8]);
    let bob = format!("bob-{}", &run[..8]);
    let author = |key: &str, name: Option<&str>, at: i64| VcsAuthorRecord {
        author_key: key.to_string(),
        display_name: name.map(str::to_string),
        source: "cli".into(),
        created_at: at,
    };
    store.upsert_author(&author(&alice, Some("Alice"), 10)).await.expect("add");
    store.upsert_author(&author(&alice, None, 20)).await.expect("again");
    store.upsert_author(&author(&bob, None, 30)).await.expect("add bob");
    let authors = store.authors().await.expect("authors");
    let stored = authors.iter().find(|a| a.author_key == alice).expect("alice");
    assert_eq!(stored, &author(&alice, Some("Alice"), 10));

    let email = format!("{run}@example.com");
    let feature = |owner: &str| VcsAuthorFeatureRecord {
        kind: "email".into(),
        value: email.clone(),
        author_key: owner.to_string(),
        source: "cli".into(),
        observed_at: 40,
        display: None,
    };
    assert_eq!(store.link(&feature(&alice)).await.expect("link"), None);
    assert_eq!(store.link(&feature(&alice)).await.expect("relink"), None);
    assert_eq!(
        store.link(&feature(&bob)).await.expect("move"),
        Some(alice.clone())
    );
    let features = store.features().await.expect("features");
    let owners: Vec<&str> = features
        .iter()
        .filter(|f| f.value == email)
        .map(|f| f.author_key.as_str())
        .collect();
    assert_eq!(owners, vec![bob.as_str()]);
    assert_eq!(
        store.unlink("email", &email).await.expect("unlink"),
        Some(bob.clone())
    );
    assert_eq!(store.unlink("email", &email).await.expect("again"), None);

    let mut bad = feature(&alice);
    bad.kind = "name".into();
    assert!(
        store.link(&bad).await.is_err(),
        "an unknown kind is refused"
    );
    let mut bad = feature(&alice);
    bad.source = "guess".into();
    assert!(
        store.link(&bad).await.is_err(),
        "an unknown source is refused"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vam_author_registry_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("db.sqlite"), &PoolConfig::default())
        .await
        .expect("sqlite");
    exercise_registry(&sqlite).await;
    exercise_registry(&open_postgres().await).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vam_commit_cache_and_report_on_both_backends() {
    let mut log = TestLog::new("vam_commit_cache_and_report_on_both_backends");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("db.sqlite"), &PoolConfig::default())
        .await
        .expect("sqlite");
    exercise(&mut log, &sqlite).await;
    exercise(&mut log, &open_postgres().await).await;
}
