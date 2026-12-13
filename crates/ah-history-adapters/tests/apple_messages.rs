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
    AppleMessagesAdapter, HelperCommand, StorePage, read_store_page,
};
use ah_local_db::history::{HistoryAdapter as _, sync_adapter};
use support::{StoreFixture, find, meter, partition, transcripts};
// The test that reads a 600 MiB attachment needs a sparse file, which
// `set_len` makes on the Unix file systems; NTFS would reserve its size.
#[cfg(unix)]
use support::sparse;

/// Every allocation of this binary is counted per thread, so a test can read
/// what a synchronous read held ([`meter::measure`]).
#[global_allocator]
static METER: meter::Meter = meter::Meter;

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

/// An attachment's text comes from its first MiB, however large the file
/// (SDS9: "at most 1 MiB read and 64 KiB kept"): a 600 MiB text file inside
/// `Attachments` gives the text of its start, and the rest of it is never
/// read (Linux) nor held. The file is sparse, so the test writes almost
/// nothing.
#[cfg(unix)]
#[test]
fn a_huge_attachment_is_read_only_up_to_its_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = chat_db(dir.path());
    let huge = dir.path().join("Attachments/cd/log-600m.txt");
    sparse(&huge, b"heron log: kestrel at dawn\n", 600 * 1024 * 1024);
    let store = rusqlite::Connection::open(&db).expect("open");
    store
        .execute(
            "INSERT INTO attachment VALUES (3, ?1, 'text/plain', 'log-600m.txt')",
            [huge.to_string_lossy()],
        )
        .expect("attachment");
    store
        .execute("INSERT INTO message_attachment_join VALUES (1, 3)", [])
        .expect("join");
    drop(store);
    let (page, read, held) = meter::measure(|| read_store_page(&db, 0, 10));
    let page = page.expect("page");
    let attachment = &page.messages[0].attachments[0];
    assert_eq!(attachment.name, "log-600m.txt");
    assert_eq!(
        attachment.text.as_deref(),
        Some("heron log: kestrel at dawn"),
        "the text of the file's first MiB"
    );
    let bound = ah_history_adapters::attachments::MAX_ATTACHMENT_BYTES as u64;
    if let Some(read) = read {
        // The store itself is read too: a few pages.
        assert!(
            read <= 2 * bound,
            "{read} bytes read; at most the first {bound} of the attachment and the store"
        );
    }
    assert!(
        held <= 16 * 1024 * 1024,
        "{held} bytes held at once; the attachment must not be read whole"
    );
}

/// The helper's output and error output are drained at once: a helper that
/// writes 1 MiB of error output before its page (far more than a pipe holds)
/// is not left blocked on that write while the daemon waits for the page,
/// which would hang the sync until the helper's timeout. A failing helper
/// that does the same ends in an error that keeps the start of its error
/// output, and only that start is held: the daemon never holds near the
/// 1 MiB at once. The runtime is a current-thread one, so the meter, which
/// counts this thread's allocations, sees the pipes' reads.
#[tokio::test(flavor = "current_thread")]
async fn a_helper_that_fills_its_error_output_first_does_not_hang() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = chat_db(dir.path());
    let page = read_store_page(&db, 0, 10).expect("page");
    let json = dir.path().join("page.json");
    std::fs::write(&json, serde_json::to_string(&page).expect("json")).expect("write");
    // Far below the helper's own timeout (`HELPER_TIMEOUT`, two minutes).
    let patience = std::time::Duration::from_secs(20);
    let noisy = "yes 'heron error line' | head -c 1048576 >&2";
    let helper = |script: String| HelperCommand {
        program: "sh".into(),
        args: vec!["-c".into(), script.into(), "reader".into()],
    };

    let adapter = AppleMessagesAdapter::new(
        helper(format!("{noisy}; cat '{}'", json.display())),
        db.clone(),
        "fixture-phone",
    );
    let read = tokio::time::timeout(patience, adapter.page(None))
        .await
        .expect("the page arrives while the helper writes its error output")
        .expect("page");
    assert!(read.complete);
    assert_eq!(read.conversations.len(), 1, "the page's one chat day");

    let adapter =
        AppleMessagesAdapter::new(helper(format!("{noisy}; exit 3")), db, "fixture-phone");
    // Twice: the first error builds the errors' one-time state (the secret
    // detectors' compiled patterns), so only the second shows what reading
    // the error output holds.
    for round in 0..2 {
        let held_before = meter::reset_peak();
        let error = tokio::time::timeout(patience, adapter.page(None))
            .await
            .expect("the failure arrives while the helper writes its error output")
            .expect_err("a failing helper");
        let held = meter::peak_since(held_before);
        let message = error.to_string();
        assert!(message.contains("heron error line"), "{message}");
        // The page's read buffer (64 KiB) and the error output kept
        // (`MAX_HELPER_ERRORS`, 4 KiB) are all it needs.
        assert!(
            round == 0 || held < 512 * 1024,
            "{held} bytes held at once while the helper's error output was read: \
             more than its start was kept"
        );
    }
}
