// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the Apple Messages adapter: the hardened reader of `chat.db` and
//! the daemon side that runs it as a helper process.
//!
//! No mock of the store: each test builds an invented `chat.db` with the
//! tables and columns the Messages app writes (`message`, `handle`, `chat`,
//! `chat_message_join`, `attachment`, `message_attachment_join`) and reads
//! it with the real hardened open. The helper process in
//! `the_daemon_runs_the_reader_as_a_helper` is `sh` printing a page the real
//! reader produced: the test is about the daemon's process boundary (the
//! arguments, the bounded output, the exit status), and the reader is the
//! real `ah history read-apple-messages` in production, whose own binary
//! test is in `ah-cli`. Every number, name and message is invented.

mod support;

use std::path::Path;

use ah_domain_types::conversation::{HistoryAuthorRole, MESSAGES_SOURCE};
use ah_history_adapters::AdapterError;
use ah_history_adapters::apple_messages::{
    AppleMessagesAdapter, HelperCommand, StoreMessage, StorePage, read_store_page,
};
use ah_local_db::history::{HistoryAdapter as _, sync_adapter};
use support::{StoreFixture, find, partition, transcripts};

/// Seconds from 2001-01-01 to 2026-10-20T08:00:00Z.
const APPLE_DAY: i64 = 1_792_483_200 - 978_307_200;

fn chat_db(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("chat.db");
    let db = rusqlite::Connection::open(&path).expect("create");
    db.execute_batch(
        "CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT);
         CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, guid TEXT, chat_identifier TEXT, display_name TEXT);
         CREATE TABLE message (ROWID INTEGER PRIMARY KEY, guid TEXT, text TEXT, attributedBody BLOB,
             date INTEGER, is_from_me INTEGER, handle_id INTEGER, thread_originator_guid TEXT,
             associated_message_type INTEGER DEFAULT 0, associated_message_guid TEXT, date_edited INTEGER DEFAULT 0);
         CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER);
         CREATE TABLE attachment (ROWID INTEGER PRIMARY KEY, filename TEXT, mime_type TEXT, transfer_name TEXT);
         CREATE TABLE message_attachment_join (message_id INTEGER, attachment_id INTEGER);
         INSERT INTO handle VALUES (1, '+15550100');
         INSERT INTO chat VALUES (1, 'iMessage;-;+15550100', '+15550100', '');",
    )
    .expect("schema");
    let mut body = b"\x04\x0bstreamtyped\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
    body.push(24);
    body.extend_from_slice(b"from the attributed body");
    let ns = 1_000_000_000i64;
    /// One `message` row of the fixture.
    struct Row<'a> {
        rowid: i64,
        guid: &'a str,
        text: Option<&'a str>,
        attributed: Option<Vec<u8>>,
        date: i64,
        from_me: i64,
        originator: Option<&'a str>,
        kind: i64,
        target: Option<&'a str>,
    }
    let plain = |rowid: i64, guid: &'static str, text: &'static str, date: i64| Row {
        rowid,
        guid,
        text: Some(text),
        attributed: None,
        date,
        from_me: 0,
        originator: None,
        kind: 0,
        target: None,
    };
    let rows = vec![
        plain(1, "G1", "the heron landed", APPLE_DAY * ns),
        Row {
            text: None,
            attributed: Some(body),
            from_me: 1,
            originator: Some("G1"),
            ..plain(2, "G2", "", (APPLE_DAY + 60) * ns)
        },
        Row {
            from_me: 1,
            kind: 2001,
            target: Some("p:0/G1"),
            ..plain(3, "G3", "Liked “the heron landed”", (APPLE_DAY + 90) * ns)
        },
        // Seconds, the scale before macOS 10.13.
        plain(4, "G4", "notes attached", APPLE_DAY + 120),
    ];
    for row in rows {
        db.execute(
            "INSERT INTO message (ROWID, guid, text, attributedBody, date, is_from_me, handle_id, \
             thread_originator_guid, associated_message_type, associated_message_guid) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9)",
            rusqlite::params![
                row.rowid,
                row.guid,
                row.text,
                row.attributed,
                row.date,
                row.from_me,
                row.originator,
                row.kind,
                row.target
            ],
        )
        .expect("message");
        db.execute("INSERT INTO chat_message_join VALUES (1, ?1)", [row.rowid])
            .expect("join");
    }
    std::fs::create_dir_all(dir.join("Attachments/ab")).expect("attachments");
    std::fs::write(
        dir.join("Attachments/ab/list.txt"),
        "kestrel nets, heron feed",
    )
    .expect("write");
    let outside = dir.join("outside.txt");
    std::fs::write(&outside, "not an attachment").expect("write");
    for (id, file) in [(1, dir.join("Attachments/ab/list.txt")), (2, outside)] {
        db.execute(
            "INSERT INTO attachment VALUES (?1, ?2, 'text/plain', ?3)",
            rusqlite::params![id, file.to_string_lossy(), format!("file-{id}.txt")],
        )
        .expect("attachment");
        db.execute("INSERT INTO message_attachment_join VALUES (4, ?1)", [id])
            .expect("join");
    }
    drop(db);
    path
}

/// The reader: texts (the column, or the typedstream when it is empty),
/// both time scales, the user's own messages, a reply's originator, a
/// tapback summarized on its target, and an attachment's text only from
/// inside the store's `Attachments` directory; paging by `ROWID`.
#[test]
fn the_reader_extracts_messages_safely() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = chat_db(dir.path());
    let page = read_store_page(&db, 0, 2).expect("page 1");
    assert!(page.more);
    assert_eq!(page.last_rowid, 2);
    assert_eq!(page.messages.len(), 2);
    assert_eq!(page.messages[0].text, "the heron landed");
    assert_eq!(page.messages[0].at, 1_792_483_200);
    assert_eq!(page.messages[0].handle.as_deref(), Some("+15550100"));
    assert_eq!(page.messages[1].text, "from the attributed body");
    assert!(page.messages[1].from_me);
    assert_eq!(page.messages[1].reply_to.as_deref(), Some("G1"));

    let page = read_store_page(&db, 2, 10).expect("page 2");
    assert!(!page.more);
    assert_eq!(page.last_rowid, 4, "the tapback row is read, not shown");
    assert_eq!(page.messages.len(), 1);
    let attachments = &page.messages[0].attachments;
    assert_eq!(attachments.len(), 2);
    assert_eq!(
        attachments[0].text.as_deref(),
        Some("kestrel nets, heron feed")
    );
    assert_eq!(
        attachments[1].text, None,
        "a file outside Attachments is not read"
    );

    // Tapbacks attach to their target when both are in a page.
    let whole = read_store_page(&db, 0, 10).expect("whole");
    assert_eq!(whole.messages[0].reactions.get("liked"), Some(&1));

    let not_a_db = dir.path().join("broken.db");
    std::fs::write(&not_a_db, "not sqlite").expect("write");
    assert!(matches!(
        read_store_page(&not_a_db, 0, 10),
        Err(AdapterError::Io { .. })
    ));
}

/// The daemon side: the helper is run with the store's path and position,
/// its JSON page becomes chat-day conversations of the account's partition,
/// the position advances to the last row; a failing helper and a helper
/// printing something else are errors, not pages.
#[tokio::test]
async fn the_daemon_runs_the_reader_as_a_helper() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = chat_db(dir.path());
    let page = read_store_page(&db, 0, 10).expect("page");
    let json = dir.path().join("page.json");
    std::fs::write(&json, serde_json::to_string(&page).expect("json")).expect("write");
    let args_log = dir.path().join("args.txt");
    let helper = HelperCommand {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            format!(
                "echo \"$@\" > '{}'; cat '{}'",
                args_log.display(),
                json.display()
            )
            .into(),
            "reader".into(),
        ],
    };
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = AppleMessagesAdapter::new(helper, db.clone(), "fixture-phone");
    assert_eq!(adapter.partition(), Some("imessage:fixture-phone"));
    assert_eq!(adapter.source(), MESSAGES_SOURCE);
    let cursor = sync_adapter(&store, &adapter, 5).await.expect("sync");
    assert!(cursor.complete);
    assert!(cursor.position.as_deref().is_some_and(|p| p.contains("\"after_rowid\":4")));
    let args = std::fs::read_to_string(&args_log).expect("args");
    assert_eq!(
        args.trim(),
        format!("--path {} --after 0 --limit 500", db.display())
    );
    let all = transcripts(&store, &partition("imessage:fixture-phone")).await;
    let day = find(&all, "iMessage;-;+15550100/2026-10-20");
    assert_eq!(day.conversation.title, "+15550100 · 2026-10-20");
    assert_eq!(day.messages.len(), 3);
    assert_eq!(day.messages[1].role, HistoryAuthorRole::SelfUser);
    assert_eq!(day.messages[1].reply_to.as_deref(), Some("G1"));
    assert_eq!(day.messages[0].reactions[0].label, "liked");

    for script in ["echo 'no such store' >&2; exit 3", "echo not-json"] {
        let helper = HelperCommand {
            program: "sh".into(),
            args: vec!["-c".into(), script.into(), "reader".into()],
        };
        let adapter = AppleMessagesAdapter::new(helper, db.clone(), "fixture-phone");
        let error = adapter.page(None).await.expect_err(script);
        assert!(
            matches!(
                error,
                AdapterError::Io { .. } | AdapterError::Malformed { .. }
            ),
            "{error}"
        );
    }
    let _: StorePage = page;
}

/// A page the reader prints is read whole up to its bound
/// (`MAX_HELPER_OUTPUT`, 64 MiB): a page of more than 100 KB, as one long
/// message makes, is not refused.
#[tokio::test]
async fn a_large_page_from_the_reader_is_read_whole() {
    let dir = tempfile::tempdir().expect("tempdir");
    let long = "the heron landed on the feeder ".repeat(4_000);
    let page = StorePage {
        messages: vec![StoreMessage {
            rowid: 1,
            guid: "G1".to_string(),
            text: long.trim().to_string(),
            at: 1_792_483_200,
            from_me: false,
            handle: Some("+15550100".to_string()),
            chat: "iMessage;-;+15550100".to_string(),
            chat_name: "+15550100".to_string(),
            reply_to: None,
            edited_at: None,
            attachments: Vec::new(),
            reactions: Default::default(),
        }],
        last_rowid: 1,
        more: false,
    };
    let json = dir.path().join("page.json");
    std::fs::write(&json, serde_json::to_string(&page).expect("json")).expect("write");
    assert!(std::fs::metadata(&json).expect("size").len() > 100_000);
    let helper = HelperCommand {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            format!("cat '{}'", json.display()).into(),
            "reader".into(),
        ],
    };
    let adapter = AppleMessagesAdapter::new(helper, dir.path().join("chat.db"), "fixture-phone");
    let read = adapter.page(None).await.expect("a page under the bound");
    assert_eq!(read.conversations.len(), 1);
    assert_eq!(read.conversations[0].messages[0].message.body, long.trim());
}
