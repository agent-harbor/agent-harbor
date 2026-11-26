// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1: the VCS activity metrics commit cache and last report
//! (`specs/VCS-Activity-Metrics.md` § "Computation and cost"; migration
//! `20261126001100_vcs_activity_metrics`).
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
