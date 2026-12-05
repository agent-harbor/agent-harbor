// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote LLM proxy store (`llm_proxy_tokens`, `llm_proxy_revoked_devices`,
//! `llm_proxy_registrations`; `specs/Remote-LLM-Proxy.md`, milestone M3) and
//! the stored usage bindings (`llm_proxy_usage_bindings`;
//! `specs/LLM-Request-Capture.md` LRC-AREQ1, "A binding outlasts a hub
//! restart") and the stored usage records (`llm_proxy_usage_records`;
//! LRC-AREQ7).
//!
//! # Mocks
//!
//! None. Every check runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each run uses fresh
//! organization and device ids, so tests sharing the cluster's database never
//! see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, DeviceTokenRefusal, LlmProxyStore, NewProxyToken, PoolConfig, PostgresConfig,
    ProxyRegistrationRow, ProxyTokenFilter, ProxyTokenKind, ProxyUsageBinding,
    ProxyUsageBindingStore, ProxyUsageRecordStore, SslMode, StoredUsageRecord,
};
use test_log::TestLog;

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn digest(seed: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(seed.as_bytes()))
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

fn device_token<'a>(
    id: &'a str,
    org: &'a str,
    sha: &'a str,
    device: &'a str,
    now: i64,
) -> NewProxyToken<'a> {
    NewProxyToken {
        token_id: id,
        org_id: org,
        kind: ProxyTokenKind::Device,
        token_sha256: sha,
        device_id: Some(device),
        label: Some("laptop"),
        user_id: Some("user-1"),
        created_at: now,
        expires_at: Some(now + 60_000),
        scopes: "",
    }
}

/// Tokens, device revocation and the registration, with tenant scoping.
async fn exercise(log: &mut TestLog, db: &Database) {
    let store = LlmProxyStore::new(db.pool());
    let (org, other_org) = (fresh("org"), fresh("org"));
    let (device_a, device_b) = (fresh("dev"), fresh("dev"));
    let now = 1_000_000;

    let (id_a, sha_a) = (fresh("tok"), digest(&fresh("a")));
    store
        .insert_device_token(&device_token(&id_a, &org, &sha_a, &device_a, now))
        .await
        .expect("insert")
        .expect("device A is not revoked");
    let (id_b, sha_b) = (fresh("tok"), digest(&fresh("b")));
    store
        .insert_device_token(&device_token(&id_b, &org, &sha_b, &device_b, now))
        .await
        .expect("insert")
        .expect("device B is not revoked");
    let (id_s, sha_s) = (fresh("tok"), digest(&fresh("s")));
    store
        .insert_service_token(&NewProxyToken {
            token_id: &id_s,
            org_id: &org,
            kind: ProxyTokenKind::Service,
            token_sha256: &sha_s,
            device_id: None,
            label: Some("proxy"),
            user_id: None,
            created_at: now,
            expires_at: None,
            scopes: "",
        })
        .await
        .expect("insert service token");

    // Lookup by digest, with the activity rule.
    let a = store.lookup(&sha_a).await.expect("lookup").expect("found");
    assert_eq!(a.token_id, id_a);
    assert_eq!(a.device_id.as_deref(), Some(device_a.as_str()));
    assert!(a.is_active_at(now + 1));
    assert!(!a.is_active_at(now + 60_000), "expired at its expiry");
    assert!(store.lookup(&digest("nobody")).await.expect("lookup").is_none());

    // Tenant scoping: another organization sees nothing.
    assert!(store.get_token(&other_org, &id_a).await.expect("get").is_none());
    assert!(
        store
            .list_tokens(&other_org, ProxyTokenFilter::default())
            .await
            .expect("list")
            .is_empty()
    );
    assert!(!store.revoke_token(&other_org, &id_a, now, "x").await.expect("revoke"));
    assert_eq!(
        store
            .revoke_device(&other_org, &device_a, now, None, None)
            .await
            .expect("revoke"),
        0
    );
    assert!(store.lookup(&sha_a).await.unwrap().unwrap().is_active_at(now + 1));
    assert!(store.allow_device(&other_org, &device_a).await.expect("allow"));

    // Filters.
    let devices = store
        .list_tokens(
            &org,
            ProxyTokenFilter {
                kind: Some(ProxyTokenKind::Device),
                ..Default::default()
            },
        )
        .await
        .expect("list");
    assert_eq!(devices.len(), 2);
    let only_a = store
        .list_tokens(
            &org,
            ProxyTokenFilter {
                device_id: Some(&device_a),
                ..Default::default()
            },
        )
        .await
        .expect("list");
    assert_eq!(only_a.len(), 1);
    assert_eq!(only_a[0].token_id, id_a);
    log.record(format!("listed {} device tokens", devices.len()));

    // Token revocation keeps the first revocation.
    assert!(store.revoke_token(&org, &id_b, now + 5, "lost").await.expect("revoke"));
    assert!(!store.revoke_token(&org, &id_b, now + 9, "again").await.expect("revoke"));
    let b = store.get_token(&org, &id_b).await.expect("get").expect("found");
    assert_eq!(b.revoked_at, Some(now + 5));
    assert_eq!(b.revoked_reason.as_deref(), Some("lost"));
    assert!(!b.is_active_at(now + 6));

    // Device revocation revokes its tokens and refuses new ones until allowed.
    assert_eq!(
        store
            .revoke_device(&org, &device_a, now + 10, Some("admin"), Some("stolen"))
            .await
            .expect("revoke device"),
        1
    );
    let a = store.lookup(&sha_a).await.unwrap().unwrap();
    assert!(a.device_revoked && a.revoked_at.is_some());
    let record = store.revoked_device(&org, &device_a).await.expect("read").expect("record");
    assert_eq!(record.revoked_at, now + 10);
    assert_eq!(record.reason.as_deref(), Some("stolen"));
    let (id_a2, sha_a2) = (fresh("tok"), digest(&fresh("a2")));
    assert_eq!(
        store
            .insert_device_token(&device_token(&id_a2, &org, &sha_a2, &device_a, now + 20))
            .await
            .expect("insert"),
        Err(DeviceTokenRefusal::DeviceRevoked)
    );
    assert!(
        store.lookup(&sha_a2).await.expect("lookup").is_none(),
        "nothing stored"
    );
    // The same device id in another organization is unaffected.
    store
        .insert_device_token(&device_token(
            &id_a2,
            &other_org,
            &sha_a2,
            &device_a,
            now + 20,
        ))
        .await
        .expect("insert")
        .expect("another organization's device is not revoked");

    assert!(store.allow_device(&org, &device_a).await.expect("allow"));
    assert!(!store.allow_device(&org, &device_a).await.expect("allow again"));
    let (id_a3, sha_a3) = (fresh("tok"), digest(&fresh("a3")));
    store
        .insert_device_token(&device_token(&id_a3, &org, &sha_a3, &device_a, now + 30))
        .await
        .expect("insert")
        .expect("allowed again");
    assert!(
        !store.lookup(&sha_a).await.unwrap().unwrap().is_active_at(now + 31),
        "allowing a device does not revive its revoked tokens"
    );

    // Constraints: one digest is one token, whatever its kind.
    assert!(
        store
            .insert_service_token(&NewProxyToken {
                token_id: &fresh("tok"),
                org_id: &org,
                kind: ProxyTokenKind::Service,
                token_sha256: &sha_a3,
                device_id: None,
                label: None,
                user_id: None,
                created_at: now,
                expires_at: None,
                scopes: "",
            })
            .await
            .is_err(),
        "a digest already stored is refused"
    );

    // Registration: per organization, replaced by a later push.
    assert!(store.registration(&org).await.expect("read").is_none());
    let mut registration = ProxyRegistrationRow {
        org_id: org.clone(),
        url: "https://proxy.example.com:18443".into(),
        ca_sha256: digest("ca-1"),
        not_after: "2036-10-17T00:00:00Z".into(),
        rotated_at: "2026-10-17T10:00:00.123456789Z".into(),
        name_constraints: r#"{"permitted_dns":["api.anthropic.com"]}"#.into(),
        service_token_id: id_s.clone(),
        updated_at: now,
        custody: None,
    };
    store.upsert_registration(&registration).await.expect("push");
    assert_eq!(
        store.registration(&org).await.expect("read").as_ref(),
        Some(&registration)
    );
    registration.ca_sha256 = digest("ca-2");
    registration.rotated_at = "2026-10-17T11:00:00Z".into();
    registration.updated_at = now + 1;
    // The custody fields arrive with a later push and round-trip verbatim.
    registration.custody =
        Some(r#"{"vault_device":"0a1b","vault_fingerprint":"ff","held_accounts":[]}"#.into());
    store.upsert_registration(&registration).await.expect("push again");
    assert_eq!(
        store.registration(&org).await.expect("read").as_ref(),
        Some(&registration)
    );
    assert!(store.registration(&other_org).await.expect("read").is_none());
}

#[tokio::test]
async fn llm_proxy_store_sqlite() {
    let mut log = TestLog::new("llm_proxy_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("proxy.db"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    exercise(&mut log, &db).await;
}

#[tokio::test]
async fn llm_proxy_store_postgres() {
    let mut log = TestLog::new("llm_proxy_store_postgres");
    let db = open_postgres().await;
    exercise(&mut log, &db).await;
}

/// The stored usage bindings on one backend: a write replaces the row
/// (owner, nullable user, capture session, time), a delete removes one row,
/// `load_since` reads by time, oldest first, and `delete_before` drops the
/// rows past their day. Rows of other tests sharing the database are told
/// apart by a fresh organization; the times are far in the past, so
/// `delete_before` removes no other test's rows.
async fn exercise_usage_bindings(log: &mut TestLog, db: &Database) {
    let store = ProxyUsageBindingStore::new(db.pool());
    let org = fresh("org");
    let binding = |session: &str, user: Option<&str>, at: i64| ProxyUsageBinding {
        org_id: org.clone(),
        ah_session_id: session.to_string(),
        user_id: user.map(str::to_string),
        device_id: "device-1".to_string(),
        capture_session_id: format!("cs-{at}"),
        last_item_at_ms: at,
    };
    let ours = |rows: Vec<ProxyUsageBinding>| {
        rows.into_iter().filter(|row| row.org_id == org).collect::<Vec<_>>()
    };
    store.upsert(&binding("s1", Some("alice"), 30)).await.expect("write s1");
    store.upsert(&binding("s1", None, 20)).await.expect("replace s1");
    store.upsert(&binding("s2", Some("bob"), 10)).await.expect("write s2");
    store.upsert(&binding("s3", Some("bob"), 40)).await.expect("write s3");
    let rows = ours(store.load_since(0).await.expect("load"));
    log.record(format!("rows: {rows:?}"));
    assert_eq!(
        rows,
        vec![
            binding("s2", Some("bob"), 10),
            binding("s1", None, 20),
            binding("s3", Some("bob"), 40)
        ],
        "oldest first; the replaced row holds the later write, NULL user included"
    );
    assert_eq!(ours(store.load_since(20).await.expect("load")).len(), 2);
    store.delete(&org, "s3").await.expect("delete s3");
    assert!(store.delete_before(15).await.expect("expire") >= 1);
    assert_eq!(
        ours(store.load_since(0).await.expect("load")),
        vec![binding("s1", None, 20)]
    );
}

#[tokio::test]
async fn llm_proxy_usage_bindings_sqlite() {
    let mut log = TestLog::new("llm_proxy_usage_bindings_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("proxy.db"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    exercise_usage_bindings(&mut log, &db).await;
}

#[tokio::test]
async fn llm_proxy_usage_bindings_postgres() {
    let mut log = TestLog::new("llm_proxy_usage_bindings_postgres");
    let db = open_postgres().await;
    exercise_usage_bindings(&mut log, &db).await;
}

/// The stored usage records on one backend (LRC-AREQ7): one batched
/// `INSERT … ON CONFLICT DO NOTHING … RETURNING` names only the rows it
/// added (a re-post adds none), a rolled-back insert leaves no row, a
/// session's rows come back by capture session then `seq` (an unnumbered
/// record last, a NULL user round-tripping), the sweep deletes by write time
/// and a session's delete removes its rows alone. A fresh organization tells
/// this run's rows apart; the times are far in the past, so the sweep
/// removes no other test's rows.
async fn exercise_usage_records(log: &mut TestLog, db: &Database) {
    let org = fresh("org");
    let record = |session: &str, request: &str, capture: &str, seq: Option<i64>, at: i64| {
        StoredUsageRecord {
            org_id: org.clone(),
            ah_session_id: session.to_string(),
            request_id: request.to_string(),
            seq,
            capture_session_id: capture.to_string(),
            user_id: (request != "anon").then(|| "alice".to_string()),
            device_id: "device-1".to_string(),
            record_json: format!("{{\"requestId\":\"{request}\"}}"),
            written_at_ms: at,
        }
    };
    let insert = |rows: Vec<StoredUsageRecord>| async move {
        let mut tx = db.pool().begin().await.expect("begin");
        let added = ProxyUsageRecordStore::insert_new(&mut tx, &rows).await.expect("insert");
        tx.commit().await.expect("commit");
        added
    };
    let first = vec![
        record("s1", "b1", "csB", Some(1), 30),
        record("s1", "a2", "csA", Some(2), 30),
        record("s1", "anon", "csA", None, 30),
        record("s1", "a1", "csA", Some(1), 30),
        record("s2", "x", "csA", Some(1), 30),
    ];
    assert_eq!(
        insert(first.clone()).await.len(),
        5,
        "every new row is named"
    );
    assert!(
        insert(first.clone()).await.is_empty(),
        "a re-post adds nothing"
    );
    let mixed = vec![first[0].clone(), record("s1", "old", "csA", Some(3), 10)];
    assert_eq!(
        insert(mixed).await,
        vec![("s1".to_string(), "old".to_string())],
        "only the added row of a mixed batch"
    );
    let mut rolled_back = db.pool().begin().await.expect("begin");
    ProxyUsageRecordStore::insert_new(
        &mut rolled_back,
        &[record("s1", "gone", "csA", Some(9), 30)],
    )
    .await
    .expect("insert");
    rolled_back.rollback().await.expect("rollback");

    let store = ProxyUsageRecordStore::new(db.pool());
    let rows = store.session_records(&org, "s1").await.expect("read s1");
    log.record(format!("rows: {rows:?}"));
    let requests: Vec<&str> = rows.iter().map(|row| row.request_id.as_str()).collect();
    assert_eq!(requests, ["a1", "a2", "old", "anon", "b1"], "reading order");
    assert_eq!(rows[3].user_id, None, "a NULL user round-trips");
    assert_eq!(
        rows[0],
        record("s1", "a1", "csA", Some(1), 30),
        "a row round-trips"
    );

    assert!(store.delete_written_before(20).await.expect("sweep") >= 1);
    let after: Vec<String> = store
        .session_records(&org, "s1")
        .await
        .expect("read s1")
        .into_iter()
        .map(|row| row.request_id)
        .collect();
    assert!(
        !after.contains(&"old".to_string()),
        "the sweep took the old row: {after:?}"
    );
    assert_eq!(
        store.delete_session(&org, "s1").await.expect("delete s1"),
        4
    );
    assert!(store.session_records(&org, "s1").await.expect("read s1").is_empty());
    assert_eq!(
        store.session_records(&org, "s2").await.expect("read s2").len(),
        1
    );
}

#[tokio::test]
async fn llm_proxy_usage_records_sqlite() {
    let mut log = TestLog::new("llm_proxy_usage_records_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("proxy.db"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    exercise_usage_records(&mut log, &db).await;
}

#[tokio::test]
async fn llm_proxy_usage_records_postgres() {
    let mut log = TestLog::new("llm_proxy_usage_records_postgres");
    let db = open_postgres().await;
    exercise_usage_records(&mut log, &db).await;
}
