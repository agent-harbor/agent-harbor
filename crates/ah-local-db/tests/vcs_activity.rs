// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1, VAM-M3 and VAM-M4: the VCS activity metrics commit cache, last
//! report, author registry and forge import lookups
//! (`specs/VCS-Activity-Metrics.md` § "Computation and cost", § "The
//! registry" and § "Forge import"; migrations
//! `20261126001300_vcs_activity_metrics`,
//! `20261127000100_vcs_activity_authors` and
//! `20261127000200_vcs_activity_forge_import`).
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
    VcsAuthorFeatureRecord, VcsAuthorRecord, VcsAuthorStore, VcsForgeLookup,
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

/// VAM-M4: the forge import's writes never replace another source's rows,
/// and its lookups round-trip.
async fn exercise_forge_import(db: &Database) {
    let store = VcsAuthorStore::new(db.pool());
    let run = uuid::Uuid::new_v4().simple().to_string();
    let carol = format!("carol-{}", &run[..8]);
    let mine = format!("mine-{}", &run[..8]);
    let author = |key: &str, source: &str| VcsAuthorRecord {
        author_key: key.to_string(),
        display_name: Some("from the forge".into()),
        source: source.into(),
        created_at: 10,
    };
    store.upsert_author(&author(&mine, "cli")).await.expect("cli author");
    assert!(store.declare_forge_author(&author(&carol, "forge")).await.expect("declare"));
    assert!(!store.declare_forge_author(&author(&carol, "forge")).await.expect("again"));
    assert!(
        !store.declare_forge_author(&author(&mine, "forge")).await.expect("cli key"),
        "the CLI's author is not taken over"
    );
    let authors = store.authors().await.expect("authors");
    let stored = authors.iter().find(|a| a.author_key == mine).expect("mine");
    assert_eq!(stored.source, "cli");

    let feature = |value: &str, owner: &str, source: &str, at: i64| VcsAuthorFeatureRecord {
        kind: "email".into(),
        value: value.to_string(),
        author_key: owner.to_string(),
        source: source.into(),
        observed_at: at,
        display: Some("github:1".into()),
    };
    let imported = format!("{run}-imported@example.com");
    let linked = format!("{run}-linked@example.com");
    assert!(store.link_forge(&feature(&imported, &carol, "forge", 20)).await.expect("new"));
    assert!(
        store.link_forge(&feature(&imported, &mine, "forge", 30)).await.expect("move"),
        "a forge row moves with the forge"
    );
    store.link(&feature(&linked, &mine, "cli", 40)).await.expect("cli link");
    assert!(
        !store.link_forge(&feature(&linked, &carol, "forge", 50)).await.expect("refused"),
        "a CLI row is never replaced by the import"
    );
    let features = store.features().await.expect("features");
    let row = |value: &str| features.iter().find(|f| f.value == value).expect("row").clone();
    assert_eq!(
        (
            row(&imported).author_key,
            row(&imported).source,
            row(&imported).observed_at
        ),
        (mine.clone(), "forge".to_string(), 30)
    );
    assert_eq!(
        (row(&linked).author_key, row(&linked).source),
        (mine.clone(), "cli".to_string())
    );

    let forge = format!("{}.github.test", &run[..8]);
    let lookup = |kind: &str, subject: &str, at: i64, outcome: &str| VcsForgeLookup {
        forge: forge.clone(),
        kind: kind.into(),
        subject: subject.into(),
        looked_up_at: at,
        outcome: outcome.into(),
    };
    store
        .record_forge_lookup(&lookup("email", &imported, 60, "not_found"))
        .await
        .expect("record");
    store
        .record_forge_lookup(&lookup("email", &imported, 70, "found"))
        .await
        .expect("replace");
    store.record_forge_lookup(&lookup("self", "", 80, "found")).await.expect("self");
    assert_eq!(
        store.forge_lookups(&forge).await.expect("lookups"),
        vec![
            lookup("email", &imported, 70, "found"),
            lookup("self", "", 80, "found")
        ]
    );
    assert!(
        store.record_forge_lookup(&lookup("guess", "x", 90, "found")).await.is_err(),
        "an unknown kind is refused"
    );
    assert!(
        store.record_forge_lookup(&lookup("keys", "x", 90, "maybe")).await.is_err(),
        "an unknown outcome is refused"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vam_forge_import_store_on_both_backends() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = Database::open_sqlite_path(&dir.path().join("db.sqlite"), &PoolConfig::default())
        .await
        .expect("sqlite");
    exercise_forge_import(&sqlite).await;
    exercise_forge_import(&open_postgres().await).await;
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
