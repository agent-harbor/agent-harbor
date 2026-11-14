// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The stores behind tracked correspondence (`email_threads`,
//! `email_thread_replies`, the reply columns of `email_outbound_messages`;
//! `specs/Communication-Channels.md` EML-AREQ3), on a SQLite file and on
//! PostgreSQL (mandatory: its absence fails the test rather than skipping half
//! of it). Each test uses fresh organization ids. No mocks.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{
    Database, EmailOutbound, EmailThreadOwner, EmailThreadOwnerKind, EmailThreads,
    MAX_REPLIES_PER_THREAD, NewOutbound, NewReply, PoolConfig, PostgresConfig, ReplyReceipt,
    ReplyRecordOutcome, ReplyState, ReplyTarget, SentOnThread, SslMode, ThreadOutcome, ThreadTurn,
};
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

async fn threads(log: &mut TestLog, db: &Database) {
    let (org_a, org_b) = (org(), org());
    let who = owner();
    let mut conn = db.pool().acquire().await.unwrap();
    let c = conn.as_mut();
    let first = SentOnThread {
        thread_id: "t1@acme.test",
        channel_id: "chan-1",
        message_id: "t1@acme.test",
        counterparty: "sales@dealer.example.test",
        subject: "Quote request",
        owner: &who,
    };
    EmailThreads::record_sent(c, &org_a, &first, true).await.unwrap();
    // The same first message recorded again (a redelivered send) is the same thread.
    EmailThreads::record_sent(c, &org_a, &first, true).await.unwrap();
    let thread = EmailThreads::get(c, &org_a, "t1@acme.test").await.unwrap().unwrap();
    log.record(format!("opened: {thread:?}"));
    assert_eq!(thread.turn, ThreadTurn::Them);
    assert_eq!(thread.counterparty, "sales@dealer.example.test");
    assert_eq!(thread.asked, "Quote request");
    assert_eq!(thread.owner, who);
    assert!(EmailThreads::get(c, &org_b, "t1@acme.test").await.unwrap().is_none());
    assert!(EmailThreads::list(c, &org_b, None, 10).await.unwrap().is_empty());

    // A follow-up is set only while it is their turn.
    assert!(
        EmailThreads::set_follow_up(
            c,
            &org_a,
            "t1@acme.test",
            "2026-12-01T09:00:00Z",
            "task-1",
            Some("remind")
        )
        .await
        .unwrap()
    );
    assert!(
        !EmailThreads::set_follow_up(
            c,
            &org_b,
            "t1@acme.test",
            "2026-12-01T09:00:00Z",
            "task-x",
            None
        )
        .await
        .unwrap(),
        "another organization cannot set it"
    );
    let thread = EmailThreads::get(c, &org_a, "t1@acme.test").await.unwrap().unwrap();
    assert_eq!(thread.follow_up_task_id.as_deref(), Some("task-1"));
    assert_eq!(thread.follow_up_text.as_deref(), Some("remind"));

    // A reply: one row, new, our turn, the follow-up cleared; a redelivery is
    // the same row.
    let reply = NewReply {
        message_id: "r1@dealer.example.test",
        sender: "sales@dealer.example.test",
        excerpt: "We can quote.",
    };
    assert_eq!(
        EmailThreads::receive_reply(c, &org_a, "t1@acme.test", &reply).await.unwrap(),
        ReplyReceipt::Recorded
    );
    assert_eq!(
        EmailThreads::receive_reply(c, &org_a, "t1@acme.test", &reply).await.unwrap(),
        ReplyReceipt::Duplicate
    );
    assert_eq!(
        EmailThreads::receive_reply(c, &org_a, "nothing@acme.test", &reply)
            .await
            .unwrap(),
        ReplyReceipt::NoThread
    );
    assert_eq!(
        EmailThreads::receive_reply(c, &org_b, "t1@acme.test", &reply).await.unwrap(),
        ReplyReceipt::NoThread,
        "another organization has no such thread"
    );
    let thread = EmailThreads::get(c, &org_a, "t1@acme.test").await.unwrap().unwrap();
    assert_eq!(thread.turn, ThreadTurn::Us);
    assert!(thread.follow_up_task_id.is_none() && thread.follow_up_at.is_none());
    assert!(
        !EmailThreads::set_follow_up(
            c,
            &org_a,
            "t1@acme.test",
            "2026-12-01T09:00:00Z",
            "task-2",
            None
        )
        .await
        .unwrap(),
        "no follow-up on a thread that waits on us"
    );
    assert_eq!(
        EmailThreads::new_reply_count(c, &org_a, "t1@acme.test").await.unwrap(),
        1
    );

    // New until a summary is recorded; recording does not change the turn.
    assert_eq!(
        EmailThreads::record_summary(
            c,
            &org_a,
            "t1@acme.test",
            "r1@dealer.example.test",
            "quoted",
            "person"
        )
        .await
        .unwrap(),
        ReplyRecordOutcome::Recorded
    );
    assert_eq!(
        EmailThreads::record_summary(c, &org_a, "t1@acme.test", "nope@x.test", "x", "person")
            .await
            .unwrap(),
        ReplyRecordOutcome::NotFound
    );
    assert_eq!(
        EmailThreads::record_summary(
            c,
            &org_b,
            "t1@acme.test",
            "r1@dealer.example.test",
            "x",
            "p"
        )
        .await
        .unwrap(),
        ReplyRecordOutcome::NotFound,
        "another organization cannot record it"
    );
    let replies = EmailThreads::replies(c, &org_a, "t1@acme.test").await.unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].state, ReplyState::Recorded);
    assert_eq!(replies[0].summary.as_deref(), Some("quoted"));
    assert_eq!(replies[0].recorded_by.as_deref(), Some("person"));
    assert_eq!(
        EmailThreads::new_reply_count(c, &org_a, "t1@acme.test").await.unwrap(),
        0
    );
    // A redelivery after recording leaves it recorded.
    assert_eq!(
        EmailThreads::receive_reply(c, &org_a, "t1@acme.test", &reply).await.unwrap(),
        ReplyReceipt::Duplicate
    );
    assert_eq!(
        EmailThreads::new_reply_count(c, &org_a, "t1@acme.test").await.unwrap(),
        0
    );

    // Listing puts our turn first; a message we send puts it back on theirs.
    EmailThreads::record_sent(
        c,
        &org_a,
        &SentOnThread {
            thread_id: "t2@acme.test",
            message_id: "t2@acme.test",
            subject: "Another",
            ..first.clone()
        },
        true,
    )
    .await
    .unwrap();
    let listed = EmailThreads::list(c, &org_a, None, 10).await.unwrap();
    assert_eq!(
        listed.iter().map(|t| t.thread_id.as_str()).collect::<Vec<_>>(),
        ["t1@acme.test", "t2@acme.test"],
        "the thread waiting on us is first"
    );
    assert_eq!(
        EmailThreads::list(c, &org_a, Some(ThreadTurn::Us), 10).await.unwrap().len(),
        1
    );
    assert_eq!(
        EmailThreads::list(c, &org_a, None, 1).await.unwrap().len(),
        1
    );
    EmailThreads::record_sent(
        c,
        &org_a,
        &SentOnThread {
            message_id: "t1-answer@acme.test",
            ..first.clone()
        },
        false,
    )
    .await
    .unwrap();
    let thread = EmailThreads::get(c, &org_a, "t1@acme.test").await.unwrap().unwrap();
    assert_eq!(thread.turn, ThreadTurn::Them);
    assert_eq!(thread.last_sent_message_id, "t1-answer@acme.test");
    // A message in a thread with no record opens nothing unless it starts one.
    EmailThreads::record_sent(
        c,
        &org_a,
        &SentOnThread {
            thread_id: "unknown@acme.test",
            message_id: "m@acme.test",
            ..first.clone()
        },
        false,
    )
    .await
    .unwrap();
    assert!(EmailThreads::get(c, &org_a, "unknown@acme.test").await.unwrap().is_none());

    // Closing records the outcome and clears the follow-up; a message reopens.
    EmailThreads::set_follow_up(
        c,
        &org_a,
        "t1@acme.test",
        "2026-12-01T09:00:00Z",
        "task-3",
        None,
    )
    .await
    .unwrap();
    assert!(
        EmailThreads::close(
            c,
            &org_a,
            "t1@acme.test",
            ThreadOutcome::Quote,
            Some("done")
        )
        .await
        .unwrap()
    );
    assert!(
        !EmailThreads::close(c, &org_b, "t1@acme.test", ThreadOutcome::Quote, None)
            .await
            .unwrap()
    );
    let thread = EmailThreads::get(c, &org_a, "t1@acme.test").await.unwrap().unwrap();
    assert_eq!(thread.turn, ThreadTurn::Closed);
    assert_eq!(thread.outcome, Some(ThreadOutcome::Quote));
    assert!(thread.follow_up_task_id.is_none());
    assert!(
        EmailThreads::clear_follow_up(c, &org_a, "t1@acme.test", None).await.is_ok(),
        "clearing nothing is not an error"
    );

    // The reply table is bounded per thread.
    for n in 0..MAX_REPLIES_PER_THREAD {
        let id = format!("bulk-{n}@dealer.example.test");
        let receipt = EmailThreads::receive_reply(
            c,
            &org_a,
            "t2@acme.test",
            &NewReply {
                message_id: &id,
                sender: "x@dealer.example.test",
                excerpt: "",
            },
        )
        .await
        .unwrap();
        assert_eq!(receipt, ReplyReceipt::Recorded, "{n}");
    }
    assert_eq!(
        EmailThreads::receive_reply(
            c,
            &org_a,
            "t2@acme.test",
            &NewReply {
                message_id: "one-too-many@dealer.example.test",
                sender: "x@dealer.example.test",
                excerpt: "",
            },
        )
        .await
        .unwrap(),
        ReplyReceipt::Capped
    );
}

/// A reminder's outbound row carries the thread and message it answers.
async fn reminder_rows(db: &Database) {
    let org_a = org();
    let who = owner();
    let mut conn = db.pool().acquire().await.unwrap();
    let c = conn.as_mut();
    let target = ReplyTarget {
        thread_id: "t1@acme.test".to_string(),
        message_id: "t1-last@acme.test".to_string(),
    };
    let row = EmailOutbound::create(
        c,
        &org_a,
        &NewOutbound {
            request_id: "41",
            channel_id: "chan-1",
            to_address: "sales@dealer.example.test",
            subject: "Re: Quote",
            owner: &who,
            reply_to: Some(&target),
        },
    )
    .await
    .unwrap();
    assert_eq!(row.reply_to, Some(target));
    let plain = EmailOutbound::create(
        c,
        &org_a,
        &NewOutbound {
            request_id: "42",
            channel_id: "chan-1",
            to_address: "sales@dealer.example.test",
            subject: "Quote",
            owner: &who,
            reply_to: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(plain.reply_to, None);
}

#[tokio::test]
async fn email_correspondence_stores_sqlite() {
    let mut log = TestLog::new("email_correspondence_stores_sqlite");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("correspondence.db")).await;
    threads(&mut log, &db).await;
    reminder_rows(&db).await;
}

#[tokio::test]
async fn email_correspondence_stores_postgres() {
    let mut log = TestLog::new("email_correspondence_stores_postgres");
    let db = open_postgres().await;
    threads(&mut log, &db).await;
    reminder_rows(&db).await;
}
