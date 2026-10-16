// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared login-mailbox store of the inbound email bridge
//! (`inbound_login_addresses`, `inbound_login_requests`;
//! `specs/Communication-Channels.md` § "Inbound email: agent mailboxes",
//! "Shared login state").
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh
//! accounts, nonces and tokens, and its times are the real clock with offsets
//! of at most a second, so the pruning one test triggers never removes a live
//! row of another test sharing the cluster's database.

#[path = "support/test_log.rs"]
mod test_log;

use std::sync::Arc;

use ah_local_db::{
    Database, HoldOutcome, InboundLoginMailboxStore, LoginMailKey, NewLoginRequest, PoolConfig,
    PostgresConfig, SslMode, TakeOutcome, login_token_sha256,
};
use sqlx::Row;
use test_log::TestLog;

const MAIL: &[u8] = br#"{"from":"no-reply@mail.anthropic.com","subject":"Sign in to Claude","body":"Open https://claude.ai/magic-link#4f2a to sign in."}"#;

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

async fn open_sqlite(path: &std::path::Path) -> Database {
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

/// Open a pending login of `account` with a window of `ttl_ms`.
async fn open_login(db: &Database, account: &str, now: i64, ttl_ms: i64) -> String {
    let nonce = uuid::Uuid::now_v7().to_string();
    InboundLoginMailboxStore::new(db.pool())
        .open_request(&NewLoginRequest {
            nonce: &nonce,
            account,
            allowed_sender_domains: &["mail.anthropic.com".to_string()],
            subject_contains: Some("Sign in"),
            issued_at: now,
            expires_at: now + ttl_ms,
        })
        .await
        .expect("open a pending login");
    nonce
}

/// The stored `sealed_mail` of a login, read directly from the table.
async fn stored_mail(db: &Database, nonce: &str) -> Option<String> {
    let sql = if db.backend() == ah_local_db::DatabaseBackend::Postgres {
        "SELECT sealed_mail FROM inbound_login_requests WHERE nonce = $1"
    } else {
        "SELECT sealed_mail FROM inbound_login_requests WHERE nonce = ?"
    };
    sqlx::query(sql)
        .bind(nonce)
        .fetch_optional(db.pool())
        .await
        .expect("read the login row")
        .and_then(|row| row.try_get::<Option<String>, _>("sealed_mail").expect("sealed_mail"))
}

/// The registry stores a hash of the token and nothing else of the address.
async fn registry(log: &mut TestLog, db: &Database) {
    let store = InboundLoginMailboxStore::new(db.pool());
    let token = "0123456789abcdefghijklmnop";
    let account = fresh("acct");
    let hash = login_token_sha256(token);
    assert_eq!(hash.len(), 64);
    assert_eq!(
        hash,
        login_token_sha256(&token.to_ascii_uppercase()),
        "canonical"
    );

    assert!(store.find_address(&hash).await.unwrap().is_none());
    store.register_address(&hash, &account, Some("alice"), now_ms()).await.unwrap();
    let found = store.find_address(&hash).await.unwrap().expect("registered");
    log.record(format!("found: {found:?}"));
    assert_eq!(found.account, account);
    assert_eq!(found.slug.as_deref(), Some("alice"));

    // Re-registering replaces; slug-less addresses store no slug.
    store.register_address(&hash, &account, None, now_ms()).await.unwrap();
    assert_eq!(store.find_address(&hash).await.unwrap().unwrap().slug, None);

    let sql = if db.backend() == ah_local_db::DatabaseBackend::Postgres {
        "SELECT token_sha256, account, slug FROM inbound_login_addresses WHERE token_sha256 = $1"
    } else {
        "SELECT token_sha256, account, slug FROM inbound_login_addresses WHERE token_sha256 = ?"
    };
    let row = sqlx::query(sql).bind(&hash).fetch_one(db.pool()).await.unwrap();
    let stored: String = row.try_get("token_sha256").unwrap();
    assert!(!stored.contains(token), "the token itself is not stored");

    assert!(store.unregister_address(&hash).await.unwrap());
    assert!(!store.unregister_address(&hash).await.unwrap());
    assert!(store.find_address(&hash).await.unwrap().is_none());
}

/// Hold, sealed at rest, single take, and deletion of the consumed login.
async fn hold_and_take(log: &mut TestLog, db: &Database) {
    let store = InboundLoginMailboxStore::new(db.pool());
    let key = LoginMailKey::generate_for_process();
    let account = fresh("acct");
    let now = now_ms();
    let nonce = open_login(db, &account, now, 300_000).await;

    assert!(matches!(
        store.take(&key, &account, now).await.unwrap(),
        TakeOutcome::Empty
    ));
    assert_eq!(
        store.hold(&key, &nonce, &account, MAIL, now).await.unwrap(),
        HoldOutcome::Held
    );
    assert_eq!(
        store.hold(&key, &nonce, &account, MAIL, now).await.unwrap(),
        HoldOutcome::AlreadyHeld,
        "one mail per login"
    );
    assert_eq!(
        store.hold(&key, &nonce, &fresh("other"), MAIL, now).await.unwrap(),
        HoldOutcome::Gone,
        "another account's login is not this account's"
    );

    let sealed = stored_mail(db, &nonce).await.expect("held");
    log.record(format!("sealed length: {}", sealed.len()));
    let text = String::from_utf8_lossy(MAIL);
    for fragment in ["magic-link", "Sign in", "anthropic", &text] {
        assert!(!sealed.contains(fragment), "plaintext at rest: {fragment}");
    }
    let rows = store.requests_for_account(&account).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].held);
    assert_eq!(rows[0].allowed_sender_domains, vec!["mail.anthropic.com"]);

    // Another key opens nothing and consumes nothing.
    let other_key = LoginMailKey::generate_for_process();
    assert!(matches!(
        store.take(&other_key, &account, now).await.unwrap(),
        TakeOutcome::Unsealable
    ));
    assert!(store.request_exists(&nonce).await.unwrap());

    match store.take(&key, &account, now).await.unwrap() {
        TakeOutcome::Taken { request, plaintext } => {
            assert_eq!(request.nonce, nonce);
            assert_eq!(plaintext.as_slice(), MAIL);
        }
        other => panic!("expected the held mail, got {other:?}"),
    }
    assert!(
        !store.request_exists(&nonce).await.unwrap(),
        "consumed = deleted"
    );
    assert!(stored_mail(db, &nonce).await.is_none());
    assert!(matches!(
        store.take(&key, &account, now).await.unwrap(),
        TakeOutcome::Empty
    ));
    assert_eq!(
        store.hold(&key, &nonce, &account, MAIL, now).await.unwrap(),
        HoldOutcome::Gone,
        "a consumed login takes no more mail"
    );

    // Closing a login deletes its held mail.
    let closed = open_login(db, &account, now, 300_000).await;
    store.hold(&key, &closed, &account, MAIL, now).await.unwrap();
    assert!(store.close_request(&closed).await.unwrap());
    assert!(stored_mail(db, &closed).await.is_none());
    assert!(!store.request_exists(&closed).await.unwrap());
}

/// Expired logins refuse mail, are not taken, and are pruned with their
/// held mail.
async fn expiry(db: &Database) {
    let store = InboundLoginMailboxStore::new(db.pool());
    let key = LoginMailKey::generate_for_process();
    let account = fresh("acct");
    let now = now_ms();
    let nonce = open_login(db, &account, now, 200).await;
    store.hold(&key, &nonce, &account, MAIL, now).await.unwrap();

    let late = open_login(db, &account, now, 200).await;
    assert_eq!(
        store.hold(&key, &late, &account, MAIL, now + 500).await.unwrap(),
        HoldOutcome::Expired
    );
    assert!(
        matches!(
            store.take(&key, &account, now + 500).await.unwrap(),
            TakeOutcome::Empty
        ),
        "mail of an expired login is never taken"
    );
    assert!(
        stored_mail(db, &nonce).await.is_some(),
        "still there until pruned"
    );
    assert!(store.prune_expired(now + 500).await.unwrap() >= 2);
    assert!(!store.request_exists(&nonce).await.unwrap());
    assert!(!store.request_exists(&late).await.unwrap());
    assert!(
        stored_mail(db, &nonce).await.is_none(),
        "held mail deleted at expiry"
    );
}

/// Run `sql` (written with `?` placeholders) binding `args` as text.
async fn exec(db: &Database, sql: &str, args: &[&str]) {
    let sql = if db.backend() == ah_local_db::DatabaseBackend::Postgres {
        let mut numbered = String::new();
        let mut index = 0;
        for ch in sql.chars() {
            if ch == '?' {
                index += 1;
                numbered.push_str(&format!("${index}"));
            } else {
                numbered.push(ch);
            }
        }
        numbered
    } else {
        sql.to_string()
    };
    let mut query = sqlx::query(&sql);
    for arg in args {
        query = query.bind(*arg);
    }
    query.execute(db.pool()).await.expect("raw statement");
}

/// A sealed mail is bound to its row: ciphertext copied onto another login of
/// the same account, onto a login of another account, or left in place while
/// the row's account is rewritten, does not open, and nothing is consumed.
/// Only the mail in the row it was sealed for is taken. (Someone with write
/// access to the database but not the key cannot redirect a login link.)
async fn sealed_mail_bound_to_its_row(db: &Database) {
    let store = InboundLoginMailboxStore::new(db.pool());
    let key = LoginMailKey::generate_for_process();
    let (alice, bob) = (fresh("alice"), fresh("bob"));
    let now = now_ms();
    let first = open_login(db, &alice, now, 300_000).await;
    let second = open_login(db, &alice, now, 300_000).await;
    let bobs = open_login(db, &bob, now, 300_000).await;
    // `first` is held earliest, so it is what a take of alice reads first.
    store.hold(&key, &first, &alice, b"first mail", now).await.unwrap();
    store.hold(&key, &second, &alice, b"second mail", now + 1).await.unwrap();
    store.hold(&key, &bobs, &bob, b"bob mail", now + 2).await.unwrap();
    let original = stored_mail(db, &first).await.expect("held");
    let unsealable = |outcome: TakeOutcome| matches!(outcome, TakeOutcome::Unsealable);

    // Another login of the same account: the nonce binding refuses it.
    let from_second = stored_mail(db, &second).await.expect("held");
    exec(
        db,
        "UPDATE inbound_login_requests SET sealed_mail = ? WHERE nonce = ?",
        &[&from_second, &first],
    )
    .await;
    assert!(
        unsealable(store.take(&key, &alice, now).await.unwrap()),
        "same-account swap"
    );

    // A login of another account.
    let from_bob = stored_mail(db, &bobs).await.expect("held");
    exec(
        db,
        "UPDATE inbound_login_requests SET sealed_mail = ? WHERE nonce = ?",
        &[&from_bob, &first],
    )
    .await;
    assert!(
        unsealable(store.take(&key, &alice, now).await.unwrap()),
        "cross-account swap"
    );

    // The genuine ciphertext, but the row moved to another account: the
    // account binding refuses it.
    exec(
        db,
        "UPDATE inbound_login_requests SET sealed_mail = ? WHERE nonce = ?",
        &[&original, &first],
    )
    .await;
    exec(
        db,
        "UPDATE inbound_login_requests SET account = ? WHERE nonce = ?",
        &[&bob, &first],
    )
    .await;
    assert!(
        unsealable(store.take(&key, &bob, now).await.unwrap()),
        "rewritten account"
    );
    assert!(
        store.request_exists(&first).await.unwrap(),
        "nothing consumed"
    );

    // Restored, the row opens for its own account.
    exec(
        db,
        "UPDATE inbound_login_requests SET account = ? WHERE nonce = ?",
        &[&alice, &first],
    )
    .await;
    match store.take(&key, &alice, now).await.unwrap() {
        TakeOutcome::Taken { request, plaintext } => {
            assert_eq!(request.nonce, first);
            assert_eq!(plaintext.as_slice(), b"first mail");
        }
        other => panic!("expected the first mail, got {other:?}"),
    }
    for nonce in [&second, &bobs] {
        assert!(store.close_request(nonce).await.unwrap());
    }
}

/// Concurrent holds for one login: exactly one is held. Concurrent takes of
/// one held mail: exactly one receives it.
async fn races(log: &mut TestLog, db: Arc<Database>) {
    let key = LoginMailKey::generate_for_process();
    let account = fresh("acct");
    let now = now_ms();
    let nonce = open_login(&db, &account, now, 300_000).await;

    let mut holds = Vec::new();
    for _ in 0..8 {
        let (db, key, account, nonce) =
            (Arc::clone(&db), key.clone(), account.clone(), nonce.clone());
        holds.push(tokio::spawn(async move {
            InboundLoginMailboxStore::new(db.pool())
                .hold(&key, &nonce, &account, MAIL, now)
                .await
        }));
    }
    let mut held = 0;
    for task in holds {
        let outcome = task.await.expect("join").expect("hold");
        log.record(format!("concurrent hold: {outcome:?}"));
        match outcome {
            HoldOutcome::Held => held += 1,
            HoldOutcome::AlreadyHeld => {}
            other => panic!("unexpected hold outcome {other:?}"),
        }
    }
    assert_eq!(held, 1, "exactly one concurrent hold wins");

    let mut takes = Vec::new();
    for _ in 0..8 {
        let (db, key, account) = (Arc::clone(&db), key.clone(), account.clone());
        takes.push(tokio::spawn(async move {
            InboundLoginMailboxStore::new(db.pool()).take(&key, &account, now).await
        }));
    }
    let mut taken = 0;
    for task in takes {
        let outcome = task.await.expect("join").expect("take");
        log.record(format!("concurrent take: {outcome:?}"));
        match outcome {
            TakeOutcome::Taken { request, .. } => {
                assert_eq!(request.nonce, nonce);
                taken += 1;
            }
            TakeOutcome::Empty => {}
            TakeOutcome::Unsealable => panic!("the right key always opens"),
        }
    }
    assert_eq!(taken, 1, "exactly one concurrent take consumes the login");
    let store = InboundLoginMailboxStore::new(db.pool());
    assert!(!store.request_exists(&nonce).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbound_login_mailbox_store_sqlite() {
    let mut log = TestLog::new("inbound_login_mailbox_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("logins.db")).await;
    registry(&mut log, &db).await;
    hold_and_take(&mut log, &db).await;
    expiry(&db).await;
    sealed_mail_bound_to_its_row(&db).await;
    races(&mut log, Arc::new(db)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbound_login_mailbox_store_postgres() {
    let mut log = TestLog::new("inbound_login_mailbox_store_postgres");
    let db = open_postgres().await;
    registry(&mut log, &db).await;
    hold_and_take(&mut log, &db).await;
    expiry(&db).await;
    sealed_mail_bound_to_its_row(&db).await;
    races(&mut log, Arc::new(db)).await;
}
