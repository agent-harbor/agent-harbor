// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The stores behind the first message an agent sends to a new address and the
//! suppression of addresses that bounced (`email_outbound_messages`,
//! `email_suppressions`; `specs/Communication-Channels.md` EML-AREQ2).
//!
//! # Mocks
//!
//! None. Every test runs against the real migrated schema, on a SQLite file
//! and on PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping half of it. Each test uses fresh
//! organization ids, so tests sharing the cluster's database never see each
//! other's rows. The stores run on a plain pooled connection here: these tables
//! are kept by a single-user server only (`UNSERVED_TENANT_TABLES` in
//! `ah-migrate`), which has no PostgreSQL tenant-transaction provider, so what
//! the tests prove on PostgreSQL is that the SQL itself is portable and that
//! every row is scoped by its `org_id`.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, EmailAgentMessages, EmailOutbound, EmailSuppressions, EmailThreadOwner,
    EmailThreadOwnerKind, NewAgentMessage, NewOutbound, OutboundState, PoolConfig, PostgresConfig,
    SslMode, SuppressionReason,
};
use std::sync::Arc;
use test_log::TestLog;

fn org() -> String {
    format!("org-{}", uuid::Uuid::new_v4().simple())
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

fn owner() -> EmailThreadOwner {
    EmailThreadOwner {
        kind: EmailThreadOwnerKind::Session,
        id: "ses_1".to_string(),
    }
}

/// Suppression: case-insensitive, first cause kept, scoped to the
/// organization, listed newest first, lifted.
async fn suppressions(log: &mut TestLog, db: &Database) {
    let (org_a, org_b) = (org(), org());
    let mut tx = db.pool().acquire().await.unwrap();
    let first = EmailSuppressions::suppress(
        tx.as_mut(),
        &org_a,
        "  <Sales@Dealer.Example.Test> ",
        SuppressionReason::HardBounce,
        "5.1.1",
        "chan-1",
    )
    .await
    .unwrap();
    log.record(format!("suppressed: {first:?}"));
    assert_eq!(
        first.address, "sales@dealer.example.test",
        "stored normalized"
    );
    assert_eq!(first.reason, SuppressionReason::HardBounce);
    // A later complaint does not replace the earlier cause.
    let again = EmailSuppressions::suppress(
        tx.as_mut(),
        &org_a,
        "SALES@dealer.example.test",
        SuppressionReason::Complaint,
        "",
        "chan-2",
    )
    .await
    .unwrap();
    assert_eq!(again, first, "the first suppression stays on record");
    let found = EmailSuppressions::find(tx.as_mut(), &org_a, "Sales@dealer.example.test")
        .await
        .unwrap();
    assert_eq!(found, Some(first.clone()), "found whatever the case");
    assert!(
        EmailSuppressions::suppress(
            tx.as_mut(),
            &org_a,
            "  ",
            SuppressionReason::Complaint,
            "",
            "c"
        )
        .await
        .is_err()
    );
    assert!(
        EmailSuppressions::suppress(
            tx.as_mut(),
            &org_a,
            &format!("{}@example.test", "a".repeat(260)),
            SuppressionReason::Complaint,
            "",
            "c"
        )
        .await
        .is_err(),
        "an over-long address is refused"
    );

    // Another organization is not affected.
    let mut tx = db.pool().acquire().await.unwrap();
    assert!(
        EmailSuppressions::find(tx.as_mut(), &org_b, "sales@dealer.example.test")
            .await
            .unwrap()
            .is_none()
    );
    assert!(EmailSuppressions::list(tx.as_mut(), &org_b).await.unwrap().is_empty());
    assert!(
        !EmailSuppressions::lift(tx.as_mut(), &org_b, "sales@dealer.example.test")
            .await
            .unwrap()
    );

    let mut tx = db.pool().acquire().await.unwrap();
    EmailSuppressions::suppress(
        tx.as_mut(),
        &org_a,
        "orders@dealer2.example.test",
        SuppressionReason::Complaint,
        "",
        "chan-1",
    )
    .await
    .unwrap();
    let listed = EmailSuppressions::list(tx.as_mut(), &org_a).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(
        EmailSuppressions::lift(tx.as_mut(), &org_a, "SALES@dealer.example.test")
            .await
            .unwrap()
    );
    assert!(
        !EmailSuppressions::lift(tx.as_mut(), &org_a, "sales@dealer.example.test")
            .await
            .unwrap()
    );
    assert!(
        EmailSuppressions::find(tx.as_mut(), &org_a, "sales@dealer.example.test")
            .await
            .unwrap()
            .is_none()
    );
}

/// Outbound messages: one claim wins, a claim can be given back, the sent and
/// refused states are final, and another organization sees nothing.
async fn outbound(log: &mut TestLog, db: &Database) {
    let (org_a, org_b) = (org(), org());
    let who = owner();
    let mut tx = db.pool().acquire().await.unwrap();
    let created = EmailOutbound::create(
        tx.as_mut(),
        &org_a,
        &NewOutbound {
            request_id: "7",
            channel_id: "chan-1",
            to_address: "sales@dealer.example.test",
            subject: "Quote",
            owner: &who,
            reply_to: None,
        },
    )
    .await
    .unwrap();
    log.record(format!("created: {created:?}"));
    assert_eq!(created.state, OutboundState::Awaiting);
    assert_eq!(created.owner, who);
    assert!(created.message_id.is_none());

    // Of many concurrent claimants exactly one wins.
    let db = Arc::new(db.clone());
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let db = Arc::clone(&db);
        let org_a = org_a.clone();
        tasks.push(tokio::spawn(async move {
            let mut tx = db.pool().acquire().await.unwrap();
            EmailOutbound::claim(tx.as_mut(), &org_a, "7").await.unwrap()
        }));
    }
    let mut winners = 0;
    for task in tasks {
        winners += usize::from(task.await.unwrap());
    }
    assert_eq!(winners, 1, "exactly one concurrent claim wins");

    let mut tx = db.pool().acquire().await.unwrap();
    assert!(
        !EmailOutbound::claim(tx.as_mut(), &org_a, "7").await.unwrap(),
        "already claimed"
    );
    // The claim can be given back after a send that did not leave...
    assert!(EmailOutbound::release(tx.as_mut(), &org_a, "7").await.unwrap());
    assert!(
        !EmailOutbound::release(tx.as_mut(), &org_a, "7").await.unwrap(),
        "only a claim is released"
    );
    // ...and taken again; sending records the ids and is final.
    assert!(EmailOutbound::claim(tx.as_mut(), &org_a, "7").await.unwrap());
    assert!(
        EmailOutbound::mark_sent(
            tx.as_mut(),
            &org_a,
            "7",
            "msg-1@acme.test",
            "msg-1@acme.test"
        )
        .await
        .unwrap()
    );
    let sent = EmailOutbound::get(tx.as_mut(), &org_a, "7").await.unwrap().expect("row");
    assert_eq!(sent.state, OutboundState::Sent);
    assert_eq!(sent.message_id.as_deref(), Some("msg-1@acme.test"));
    assert_eq!(sent.thread_id.as_deref(), Some("msg-1@acme.test"));
    assert!(
        !EmailOutbound::claim(tx.as_mut(), &org_a, "7").await.unwrap(),
        "a sent message is never claimed"
    );
    assert!(!EmailOutbound::mark_refused(tx.as_mut(), &org_a, "7", "late").await.unwrap());

    // A refused message is final too, and keeps its reason.
    EmailOutbound::create(
        tx.as_mut(),
        &org_a,
        &NewOutbound {
            request_id: "8",
            channel_id: "chan-1",
            to_address: "orders@dealer2.example.test",
            subject: "Quote",
            owner: &who,
            reply_to: None,
        },
    )
    .await
    .unwrap();
    assert!(
        !EmailOutbound::mark_refused(tx.as_mut(), &org_a, "8", "unclaimed")
            .await
            .unwrap(),
        "only a claimed message is refused"
    );
    assert!(EmailOutbound::claim(tx.as_mut(), &org_a, "8").await.unwrap());
    assert!(
        EmailOutbound::mark_refused(tx.as_mut(), &org_a, "8", "suppressed")
            .await
            .unwrap()
    );
    let refused = EmailOutbound::get(tx.as_mut(), &org_a, "8").await.unwrap().expect("row");
    assert_eq!(refused.state, OutboundState::Refused);
    assert_eq!(refused.refusal.as_deref(), Some("suppressed"));
    assert!(!EmailOutbound::claim(tx.as_mut(), &org_a, "8").await.unwrap());
    // The same request id cannot be recorded twice.
    assert!(
        EmailOutbound::create(
            tx.as_mut(),
            &org_a,
            &NewOutbound {
                request_id: "8",
                channel_id: "chan-1",
                to_address: "x@y.example.test",
                subject: "Dup",
                owner: &who,
                reply_to: None,
            },
        )
        .await
        .is_err()
    );

    // Another organization sees none of it and claims nothing.
    let mut tx = db.pool().acquire().await.unwrap();
    assert!(EmailOutbound::get(tx.as_mut(), &org_b, "7").await.unwrap().is_none());
    assert!(!EmailOutbound::claim(tx.as_mut(), &org_b, "7").await.unwrap());
}

/// `sent_to` finds an address among a message's recipients, exactly, and only
/// in the organization's own messages.
async fn sent_to(log: &mut TestLog, db: &Database) {
    let (org_a, org_b) = (org(), org());
    let who = owner();
    let recipients = vec![
        "sales@dealer.example.test".to_string(),
        "Odd_%Name@Dealer2.example.test".to_string(),
    ];
    let mut tx = db.pool().acquire().await.unwrap();
    EmailAgentMessages::record(
        tx.as_mut(),
        &org_a,
        &NewAgentMessage {
            message_id: "<m-1@acme.test>",
            channel_id: "chan-1",
            thread_id: None,
            recipients: &recipients,
            subject: "Quote",
            owner: &who,
        },
    )
    .await
    .unwrap();
    for (address, expected) in [
        ("sales@dealer.example.test", true),
        ("SALES@Dealer.Example.Test", true),
        ("odd_%name@dealer2.example.test", true),
        ("dealer.example.test", false),
        ("ales@dealer.example.test", false),
        ("xsales@dealer.example.test", false),
        ("%", false),
        ("odd__name@dealer2.example.test", false),
        ("", false),
    ] {
        let found = EmailAgentMessages::sent_to(tx.as_mut(), &org_a, address).await.unwrap();
        log.record(format!("sent_to {address:?}: {found}"));
        assert_eq!(found, expected, "{address:?}");
    }
    let mut tx = db.pool().acquire().await.unwrap();
    assert!(
        !EmailAgentMessages::sent_to(tx.as_mut(), &org_b, "sales@dealer.example.test")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn email_first_message_stores_sqlite() {
    let mut log = TestLog::new("email_first_message_stores_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("first-messages.db")).await;
    suppressions(&mut log, &db).await;
    outbound(&mut log, &db).await;
    sent_to(&mut log, &db).await;
}

#[tokio::test]
async fn email_first_message_stores_postgres() {
    let mut log = TestLog::new("email_first_message_stores_postgres");
    let db = open_postgres().await;
    suppressions(&mut log, &db).await;
    outbound(&mut log, &db).await;
    sent_to(&mut log, &db).await;
}
