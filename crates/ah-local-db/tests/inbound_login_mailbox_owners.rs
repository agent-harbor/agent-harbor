// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The owner store of the login mailboxes (`inbound_login_mailbox_owners`
//! and the tenant-less login tables it keys;
//! `specs/Email-Login-Link-Forwarding.md` § "Production Login-Mailbox Entry
//! Point", "Identity, Uniqueness and Authorization"; Inbound Email M3B).
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each run uses a fresh
//! organization id, so tests sharing the cluster's database never see each
//! other's owners, and its times are the real clock, so the pruning another
//! test triggers never removes a live row of this one.

#[path = "support/test_log.rs"]
mod test_log;

use std::collections::BTreeSet;
use std::sync::Arc;

use ah_local_db::{
    CHANNEL_STATE_ACTIVE, CHANNEL_STATE_PENDING_VERIFICATION, ClosePendingOutcome, Database,
    HoldOutcome, InboundLoginMailboxOwners, InboundLoginMailboxStore, LoginMailKey,
    LoginMailboxCreateOutcome, NewLoginMailbox, NewPendingLogin, PoolConfig, PostgresConfig,
    RotatedAddress, SslMode, login_token_sha256,
};
use test_log::TestLog;

const MAIL: &[u8] = br#"{"from":"no-reply@mail.anthropic.com","subject":"Sign in","body":"Open https://claude.ai/magic-link#4f2a to sign in."}"#;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn fresh_token() -> String {
    login_token_sha256(&uuid::Uuid::new_v4().simple().to_string())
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
            max_connections: 16,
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

/// One owner of the run.
#[derive(Clone)]
struct Owner {
    org: String,
    user: String,
}

/// Set up a mailbox for `owner`, committing on success.
async fn create(
    db: &Database,
    owner: &Owner,
    account: &str,
    max_per_user: u64,
) -> LoginMailboxCreateOutcome {
    let mailbox_id = uuid::Uuid::now_v7().to_string();
    let token = fresh_token();
    let mut tx = db.pool().begin().await.expect("tx");
    let outcome = InboundLoginMailboxOwners::create(
        tx.as_mut(),
        &NewLoginMailbox {
            mailbox_id: &mailbox_id,
            org_id: &owner.org,
            user_id: &owner.user,
            account,
            slug: Some("owner-slug"),
            token_sha256: &token,
            created_at: now_ms(),
            max_per_user,
            channel_state: CHANNEL_STATE_ACTIVE,
        },
    )
    .await
    .expect("create");
    if matches!(outcome, LoginMailboxCreateOutcome::Created(_)) {
        tx.commit().await.expect("commit");
    } else {
        tx.rollback().await.expect("rollback");
    }
    outcome
}

async fn registered(db: &Database, mailbox_id: &str) -> u64 {
    let mut conn = db.pool().acquire().await.expect("conn");
    InboundLoginMailboxOwners::registered_address_count(&mut conn, mailbox_id)
        .await
        .expect("count")
}

async fn open_login(
    db: &Database,
    owner: &Owner,
    account: &str,
    profile: &str,
) -> (String, Vec<String>) {
    let nonce = uuid::Uuid::now_v7().to_string();
    let now = now_ms();
    let domains = vec!["mail.anthropic.com".to_string()];
    let mut tx = db.pool().begin().await.expect("tx");
    let (_, superseded) = InboundLoginMailboxOwners::open_pending(
        tx.as_mut(),
        &owner.org,
        &owner.user,
        account,
        &NewPendingLogin {
            nonce: &nonce,
            allowed_sender_domains: &domains,
            subject_contains: None,
            issued_at: now,
            expires_at: now + 300_000,
        },
        profile,
    )
    .await
    .expect("open")
    .expect("the mailbox exists");
    tx.commit().await.expect("commit");
    (nonce, superseded)
}

async fn rotate(db: &Database, owner: &Owner, account: &str) -> Option<String> {
    let token = fresh_token();
    let mut tx = db.pool().begin().await.expect("tx");
    let rotated = InboundLoginMailboxOwners::rotate(
        tx.as_mut(),
        &owner.org,
        &owner.user,
        account,
        now_ms(),
        |row| {
            Ok(RotatedAddress {
                token_sha256: token.clone(),
                slug: row.slug.clone(),
                value: (),
            })
        },
    )
    .await
    .expect("rotate");
    tx.commit().await.expect("commit");
    rotated.map(|_| token)
}

/// Uniqueness per `(org, user, account)`, distinct mailbox ids for equal
/// account names of different owners, the cap (also under concurrent mints),
/// and owner-scoped reads.
async fn uniqueness_and_cap(log: &mut TestLog, db: Arc<Database>, org: &str) {
    let alice = Owner {
        org: org.to_string(),
        user: "alice".to_string(),
    };
    let bob = Owner {
        org: org.to_string(),
        user: "bob".to_string(),
    };
    let elsewhere = Owner {
        org: uuid::Uuid::new_v4().to_string(),
        user: "alice".to_string(),
    };

    let LoginMailboxCreateOutcome::Created(first) = create(&db, &alice, "claude-work", 3).await
    else {
        panic!("the first mailbox is created");
    };
    assert_eq!(first.mailbox_id.len(), 36);
    assert_eq!(registered(&db, &first.mailbox_id).await, 1);
    assert_eq!(
        create(&db, &alice, "claude-work", 3).await,
        LoginMailboxCreateOutcome::Exists,
        "one mailbox per owner and account"
    );
    let mut ids = BTreeSet::from([first.mailbox_id.clone()]);
    for other in [&bob, &elsewhere] {
        let LoginMailboxCreateOutcome::Created(row) = create(&db, other, "claude-work", 3).await
        else {
            panic!("another owner may name an account alike");
        };
        assert!(
            ids.insert(row.mailbox_id),
            "mailbox ids are deployment-unique"
        );
    }
    log.record(format!("distinct mailbox ids: {}", ids.len()));

    let mut conn = db.pool().acquire().await.expect("conn");
    assert!(
        InboundLoginMailboxOwners::get(&mut conn, org, "mallory", "claude-work")
            .await
            .expect("get")
            .is_none(),
        "another user does not see the mailbox"
    );
    drop(conn);

    // Concurrent mints of eight accounts against a cap of three, of which
    // one is already used: exactly two more are created.
    let mut mints = Vec::new();
    for index in 0..8 {
        let (db, alice) = (Arc::clone(&db), alice.clone());
        mints.push(tokio::spawn(async move {
            create(&db, &alice, &format!("acct-{index}"), 3).await
        }));
    }
    let mut created = 0;
    for mint in mints {
        match mint.await.expect("join") {
            LoginMailboxCreateOutcome::Created(_) => created += 1,
            LoginMailboxCreateOutcome::LimitReached { limit } => assert_eq!(limit, 3),
            LoginMailboxCreateOutcome::Exists => panic!("every account is distinct"),
        }
    }
    log.record(format!("concurrent mints created: {created}"));
    assert_eq!(created, 2, "the cap holds under concurrent mints");
    let mut conn = db.pool().acquire().await.expect("conn");
    assert_eq!(
        InboundLoginMailboxOwners::list(&mut conn, org, "alice")
            .await
            .expect("list")
            .len(),
        3
    );
}

/// Rotation re-registers exactly one address and closes the pending login
/// with its held mail, also under concurrent rotations; an open supersedes.
async fn atomic_rotate(log: &mut TestLog, db: Arc<Database>, org: &str) {
    let owner = Owner {
        org: org.to_string(),
        user: "rotator".to_string(),
    };
    let LoginMailboxCreateOutcome::Created(row) = create(&db, &owner, "codex-main", 50).await
    else {
        panic!("created");
    };
    let store = InboundLoginMailboxStore::new(db.pool());
    let key = LoginMailKey::generate_for_process();

    let (first, superseded) = open_login(&db, &owner, "codex-main", "claude").await;
    assert!(superseded.is_empty());
    let (second, superseded) = open_login(&db, &owner, "codex-main", "openai").await;
    assert_eq!(
        superseded,
        std::slice::from_ref(&first),
        "a second open supersedes the first"
    );
    assert!(!store.request_exists(&first).await.unwrap());
    assert_eq!(
        store.hold(&key, &second, &row.mailbox_id, MAIL, now_ms()).await.unwrap(),
        HoldOutcome::Held
    );
    let mut conn = db.pool().acquire().await.expect("conn");
    let profile = InboundLoginMailboxOwners::get(&mut conn, org, "rotator", "codex-main")
        .await
        .unwrap()
        .and_then(|row| row.pending_profile);
    assert_eq!(profile.as_deref(), Some("openai"));
    drop(conn);

    let fresh = rotate(&db, &owner, "codex-main").await.expect("rotated");
    assert!(store.find_address(&fresh).await.unwrap().is_some());
    assert_eq!(registered(&db, &row.mailbox_id).await, 1);
    assert!(
        !store.request_exists(&second).await.unwrap(),
        "rotation closes the login"
    );
    assert_eq!(store.held_count_for_account(&row.mailbox_id).await, 0);

    let mut rotations = Vec::new();
    for _ in 0..8 {
        let (db, owner) = (Arc::clone(&db), owner.clone());
        rotations.push(tokio::spawn(async move {
            rotate(&db, &owner, "codex-main").await
        }));
    }
    let mut tokens = Vec::new();
    for rotation in rotations {
        tokens.push(rotation.await.expect("join").expect("rotated"));
    }
    let live: Vec<&String> = {
        let mut live = Vec::new();
        for token in &tokens {
            if store.find_address(token).await.unwrap().is_some() {
                live.push(token);
            }
        }
        live
    };
    log.record(format!(
        "live addresses after concurrent rotations: {}",
        live.len()
    ));
    assert_eq!(
        live.len(),
        1,
        "exactly one address survives concurrent rotations"
    );
    assert_eq!(registered(&db, &row.mailbox_id).await, 1);
    assert!(store.find_address(&fresh).await.unwrap().is_none());
    assert!(
        rotate(
            &db,
            &Owner {
                user: "nobody".into(),
                ..owner
            },
            "codex-main"
        )
        .await
        .is_none()
    );
}

/// Revocation deletes the owner row, its address, its pending login and the
/// held mail together; closing is owner-scoped.
async fn atomic_delete(db: &Database, org: &str) {
    let owner = Owner {
        org: org.to_string(),
        user: "revoker".to_string(),
    };
    let LoginMailboxCreateOutcome::Created(row) = create(db, &owner, "cursor-1", 50).await else {
        panic!("created");
    };
    let store = InboundLoginMailboxStore::new(db.pool());
    let key = LoginMailKey::generate_for_process();
    let (nonce, _) = open_login(db, &owner, "cursor-1", "cursor").await;
    assert_eq!(
        store.hold(&key, &nonce, &row.mailbox_id, MAIL, now_ms()).await.unwrap(),
        HoldOutcome::Held
    );

    // Another user cannot close it.
    let mut tx = db.pool().begin().await.expect("tx");
    assert_eq!(
        InboundLoginMailboxOwners::close_pending(tx.as_mut(), org, "intruder", "cursor-1", &nonce)
            .await
            .expect("close"),
        ClosePendingOutcome::NoMailbox
    );
    tx.commit().await.expect("commit");
    assert!(store.request_exists(&nonce).await.unwrap());

    let mut tx = db.pool().begin().await.expect("tx");
    let change = InboundLoginMailboxOwners::delete(tx.as_mut(), org, "revoker", "cursor-1")
        .await
        .expect("delete")
        .expect("existed");
    tx.commit().await.expect("commit");
    assert_eq!(change.unregistered_addresses, 1);
    assert_eq!(change.closed_logins, std::slice::from_ref(&nonce));
    assert_eq!(registered(db, &row.mailbox_id).await, 0);
    assert!(!store.request_exists(&nonce).await.unwrap());
    assert_eq!(store.held_count_for_account(&row.mailbox_id).await, 0);
    let mut tx = db.pool().begin().await.expect("tx");
    assert!(
        InboundLoginMailboxOwners::delete(tx.as_mut(), org, "revoker", "cursor-1")
            .await
            .expect("delete")
            .is_none()
    );
    assert!(
        InboundLoginMailboxOwners::get(tx.as_mut(), org, "revoker", "cursor-1")
            .await
            .expect("get")
            .is_none()
    );
    tx.commit().await.expect("commit");
}

/// Counts held mail for one account, through the store's take-free probe.
trait HeldCount {
    async fn held_count_for_account(&self, account: &str) -> u64;
}

impl HeldCount for InboundLoginMailboxStore<'_> {
    async fn held_count_for_account(&self, account: &str) -> u64 {
        self.requests_for_account(account)
            .await
            .expect("requests")
            .iter()
            .filter(|request| request.held)
            .count() as u64
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbound_login_mailbox_owners_store_sqlite() {
    let mut log = TestLog::new("inbound_login_mailbox_owners_store_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(open_sqlite(&dir.path().join("owners.db")).await);
    let org = uuid::Uuid::new_v4().to_string();
    uniqueness_and_cap(&mut log, Arc::clone(&db), &org).await;
    atomic_rotate(&mut log, Arc::clone(&db), &org).await;
    atomic_delete(&db, &org).await;
    channel_state_and_arrivals(&mut log, &db, &org).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inbound_login_mailbox_owners_store_postgres() {
    let mut log = TestLog::new("inbound_login_mailbox_owners_store_postgres");
    let db = Arc::new(open_postgres().await);
    let org = uuid::Uuid::new_v4().to_string();
    uniqueness_and_cap(&mut log, Arc::clone(&db), &org).await;
    atomic_rotate(&mut log, Arc::clone(&db), &org).await;
    atomic_delete(&db, &org).await;
    channel_state_and_arrivals(&mut log, &db, &org).await;
}

/// Credential-Automation M23 part T2A (`specs/Email-Login-Link-Forwarding.md`
/// § 5, "Activation" and "Arrival record"): a mailbox set up as M3B does is
/// `active`; a Tier-2 one starts `pending-verification`; an open login
/// records its purpose and a taken probe is recorded; activation moves the
/// mailbox to `active` once, for its owner only; the arrival record holds
/// metadata only, is read by mailbox id and time, and is pruned after 24
/// hours.
async fn channel_state_and_arrivals(log: &mut TestLog, db: &Database, org: &str) {
    let owner = Owner {
        org: org.to_string(),
        user: "tier2-user".to_string(),
    };
    let stranger = Owner {
        org: org.to_string(),
        user: "tier2-stranger".to_string(),
    };
    let LoginMailboxCreateOutcome::Created(m3b) = create(db, &owner, "m3b-acct", 10).await else {
        panic!("the M3B-style mailbox is created");
    };
    assert_eq!(m3b.channel_state, CHANNEL_STATE_ACTIVE);

    let mailbox_id = uuid::Uuid::now_v7().to_string();
    let token = fresh_token();
    let mut tx = db.pool().begin().await.expect("tx");
    let outcome = InboundLoginMailboxOwners::create(
        tx.as_mut(),
        &NewLoginMailbox {
            mailbox_id: &mailbox_id,
            org_id: &owner.org,
            user_id: &owner.user,
            account: "tier2-acct",
            slug: Some("tier2"),
            token_sha256: &token,
            created_at: now_ms(),
            max_per_user: 10,
            channel_state: CHANNEL_STATE_PENDING_VERIFICATION,
        },
    )
    .await
    .expect("create");
    tx.commit().await.expect("commit");
    let LoginMailboxCreateOutcome::Created(row) = outcome else {
        panic!("the Tier-2 mailbox is created");
    };
    assert_eq!(row.channel_state, CHANNEL_STATE_PENDING_VERIFICATION);
    assert_eq!(row.activated_at, None);

    let nonce = uuid::Uuid::now_v7().to_string();
    let now = now_ms();
    let domains = vec!["mail.anthropic.com".to_string()];
    let mut tx = db.pool().begin().await.expect("tx");
    let (opened, _) = InboundLoginMailboxOwners::open_pending_with_purpose(
        tx.as_mut(),
        &owner.org,
        &owner.user,
        "tier2-acct",
        &NewPendingLogin {
            nonce: &nonce,
            allowed_sender_domains: &domains,
            subject_contains: None,
            issued_at: now,
            expires_at: now + 300_000,
        },
        "claude",
        "probe",
    )
    .await
    .expect("open")
    .expect("the owner's mailbox");
    tx.commit().await.expect("commit");
    assert_eq!(opened.pending_purpose.as_deref(), Some("probe"));
    assert_eq!(opened.pending_profile.as_deref(), Some("claude"));

    let mut conn = db.pool().acquire().await.expect("conn");
    InboundLoginMailboxOwners::record_probe_taken(&mut conn, &mailbox_id, &nonce)
        .await
        .expect("record the probe");
    let row = InboundLoginMailboxOwners::get(&mut conn, &owner.org, &owner.user, "tier2-acct")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(row.probe_taken_nonce.as_deref(), Some(nonce.as_str()));

    let record = r#"{"mode":"agent-interactive"}"#;
    assert!(
        InboundLoginMailboxOwners::activate(
            &mut conn,
            &stranger.org,
            &stranger.user,
            "tier2-acct",
            record,
            now
        )
        .await
        .expect("activate")
        .is_none(),
        "another owner cannot activate it"
    );
    let active = InboundLoginMailboxOwners::activate(
        &mut conn,
        &owner.org,
        &owner.user,
        "tier2-acct",
        record,
        now,
    )
    .await
    .expect("activate")
    .expect("activated");
    assert_eq!(active.channel_state, CHANNEL_STATE_ACTIVE);
    assert_eq!(active.activated_at, Some(now));
    assert!(
        InboundLoginMailboxOwners::activate(
            &mut conn,
            &owner.org,
            &owner.user,
            "tier2-acct",
            record,
            now
        )
        .await
        .expect("activate")
        .is_none(),
        "an active mailbox is not activated again"
    );
    assert!(
        InboundLoginMailboxOwners::activate(
            &mut conn,
            &owner.org,
            &owner.user,
            "m3b-acct",
            record,
            now
        )
        .await
        .expect("activate")
        .is_none(),
        "an M3B mailbox is active already"
    );

    let store = InboundLoginMailboxStore::new(db.pool());
    let old = now - ah_local_db::LOGIN_ARRIVAL_RETENTION_MS - 60_000;
    store
        .record_arrival(&mailbox_id, old, "old.example.org", true, "delivered")
        .await
        .expect("record");
    store
        .record_arrival(&mailbox_id, now, "Mail.Anthropic.COM", true, "delivered")
        .await
        .expect("record");
    store
        .record_arrival(
            &mailbox_id,
            now + 1,
            "checks.example.net",
            false,
            "unauthenticated",
        )
        .await
        .expect("record");
    let recent = InboundLoginMailboxOwners::arrivals(&mut conn, &mailbox_id, now - 1_000)
        .await
        .expect("arrivals");
    log.record(format!("arrivals: {recent:?}"));
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].sender_domain, "mail.anthropic.com");
    assert!(recent[0].authenticated);
    assert_eq!(recent[1].sender_domain, "checks.example.net");
    assert!(!recent[1].authenticated);
    assert_eq!(recent[1].outcome, "unauthenticated");
    assert!(
        InboundLoginMailboxOwners::arrivals(&mut conn, &mailbox_id, old - 1)
            .await
            .expect("arrivals")
            .iter()
            .all(|a| a.sender_domain != "old.example.org"),
        "arrivals older than 24 hours are pruned"
    );
    assert!(
        InboundLoginMailboxOwners::arrivals(&mut conn, &m3b.mailbox_id, 0)
            .await
            .expect("arrivals")
            .is_empty(),
        "arrivals are read by mailbox"
    );
}
