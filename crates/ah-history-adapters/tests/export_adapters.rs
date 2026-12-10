// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the export adapters (a Slack workspace export, a Telegram Desktop
//! export, a Discord data package, WhatsApp chat exports) end to end into
//! the real history store.
//!
//! No mock: each test writes an invented export in the platform's documented
//! layout into a temporary directory and reads it with the real parser and
//! the real store. Every name, number and message is an invented fixture.

mod support;

use std::path::Path;

use ah_domain_types::conversation::{HistoryAuthorRole, MESSAGES_SOURCE};
use ah_history_adapters::AdapterError;
use ah_history_adapters::exports::discord::DiscordExport;
use ah_history_adapters::exports::slack::SlackExport;
use ah_history_adapters::exports::telegram::TelegramExport;
use ah_history_adapters::exports::whatsapp::WhatsappExport;
use ah_history_adapters::exports::{ExportAdapter, ExportParser};
use ah_local_db::history::{HistoryAdapter as _, HistoryStore as _, sync_adapter};
use support::{StoreFixture, every_source, find, partition, transcripts};

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, content).expect("write");
}

fn slack_export(root: &Path) {
    write(
        &root.join("users.json"),
        r#"[{"id": "U0SELF", "name": "fixture.self", "profile": {"display_name": "Fixture Self"}},
            {"id": "U0ADA", "name": "fixture.ada", "profile": {"display_name": "Fixture Ada"}}]"#,
    );
    write(
        &root.join("channels.json"),
        r#"[{"id": "C0GEN", "name": "general"}]"#,
    );
    write(
        &root.join("dms.json"),
        r#"[{"id": "D0DM", "members": ["U0SELF", "U0ADA"]}]"#,
    );
    write(
        &root.join("general/2026-10-20.json"),
        r#"[{"ts": "1792483200.000100", "user": "U0ADA", "text": "*Plan*: ask <@U0SELF>",
             "thread_ts": "1792483200.000100", "reply_count": 1},
            {"ts": "1792483260.000100", "user": "U0SELF", "text": "on it",
             "thread_ts": "1792483200.000100",
             "files": [{"id": "F1", "name": "steps.md", "preview": "1. heron\n2. kestrel"}]}]"#,
    );
    write(
        &root.join("general/2026-10-21.json"),
        r#"[{"ts": "1792569660.000100", "user": "U0ADA", "text": "late reply",
             "thread_ts": "1792483200.000100"}]"#,
    );
    write(
        &root.join("D0DM/2026-10-20.json"),
        r#"[{"ts": "1792483300.000100", "user": "U0ADA", "text": "private note"}]"#,
    );
}

/// A Slack export: channels and DMs, a thread's late reply in its root's
/// day, mentions and authors named, the user's own messages `self` by name,
/// a post's text kept; one conversation per page, resumed after a reopen.
#[tokio::test]
async fn a_slack_export_is_read_paged_and_resumed() {
    let dir = tempfile::tempdir().expect("tempdir");
    slack_export(dir.path());
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = ExportAdapter::new(
        SlackExport,
        dir.path().to_path_buf(),
        "T0FIX",
        vec!["Fixture Self".to_string()],
    )
    .with_per_page(1);
    assert_eq!(adapter.partition(), Some("slack:T0FIX"));
    assert_eq!(adapter.source(), MESSAGES_SOURCE);
    sync_adapter(&store, &adapter, 1).await.expect("page 1");
    drop(store);
    let store = fixture.open().await;
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    assert_eq!(
        cursor.synced_conversations, 2,
        "each conversation written once"
    );
    let all = transcripts(&store, &partition("slack:T0FIX")).await;
    let day = find(&all, "C0GEN/2026-10-20");
    let bodies: Vec<&str> = day.messages.iter().map(|m| m.message.body.as_str()).collect();
    assert_eq!(
        bodies,
        ["**Plan**: ask @Fixture Self", "on it", "late reply"]
    );
    assert_eq!(day.messages[1].role, HistoryAuthorRole::SelfUser);
    assert_eq!(
        day.messages[2].reply_to.as_deref(),
        Some("1792483200.000100")
    );
    assert_eq!(
        day.messages[1].attachments[0].extracted_text.as_deref(),
        Some("1. heron\n2. kestrel")
    );
    let dm = find(&all, "D0DM/2026-10-20");
    assert_eq!(
        dm.conversation.title,
        "Direct message with Fixture Ada · 2026-10-20"
    );

    // An unchanged export has nothing more to read.
    store
        .reopen_sync_cursor(MESSAGES_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    let again = adapter.page(cursor.position.as_deref()).expect("page");
    assert!(again.complete && again.conversations.is_empty());
}

/// A Telegram export with personal information: entities as Markdown,
/// replies, reactions, the user's own messages by id, a service message as
/// `bot`, an exported text file's content kept; a file path out of the
/// export is not read.
#[tokio::test]
async fn a_telegram_export_is_rendered_and_threaded() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(&dir.path().join("files/notes.txt"), "the heron list");
    let outside = tempfile::tempdir().expect("outside");
    write(&outside.path().join("secret.txt"), "not part of the export");
    let escape = format!(
        "../{}/secret.txt",
        outside.path().file_name().unwrap().to_string_lossy()
    );
    let document = serde_json::json!({
        "personal_information": {"user_id": 1001, "first_name": "Fixture"},
        "chats": {"list": [{
            "name": "Fixture Bea", "type": "personal_chat", "id": 2002,
            "messages": [
                {"id": 1, "type": "service", "date": "2026-10-20T08:00:00", "date_unixtime": "1792483200",
                 "actor": "Fixture Bea", "actor_id": "user2002", "action": "phone_call", "text": ""},
                {"id": 2, "type": "message", "date": "2026-10-20T08:01:00", "date_unixtime": "1792483260",
                 "from": "Fixture Bea", "from_id": "user2002",
                 "text": ["See ", {"type": "bold", "text": "this"}, " ",
                          {"type": "text_link", "text": "doc", "href": "https://docs.example/1"}],
                 "reactions": [{"type": "emoji", "count": 1, "emoji": "👍"}]},
                {"id": 3, "type": "message", "date": "2026-10-20T08:02:00", "date_unixtime": "1792483320",
                 "from": "Fixture", "from_id": "user1001", "reply_to_message_id": 2,
                 "text": "attached", "file": "files/notes.txt", "file_name": "notes.txt",
                 "mime_type": "text/plain"},
                {"id": 4, "type": "message", "date": "2026-10-20T08:03:00", "date_unixtime": "1792483380",
                 "from": "Fixture Bea", "from_id": "user2002", "text": "sneaky",
                 "file": escape, "file_name": "secret.txt", "mime_type": "text/plain"}
            ]
        }]}
    });
    write(&dir.path().join("result.json"), &document.to_string());
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = ExportAdapter::new(
        TelegramExport,
        dir.path().to_path_buf(),
        "fixture-phone",
        Vec::new(),
    );
    sync_adapter(&store, &adapter, 10).await.expect("sync");
    let all = transcripts(&store, &partition("telegram:fixture-phone")).await;
    let day = find(&all, "2002/2026-10-20");
    assert_eq!(day.conversation.title, "Fixture Bea · 2026-10-20");
    assert_eq!(day.messages[0].role, HistoryAuthorRole::Bot);
    assert_eq!(
        day.messages[1].message.body,
        "See **this** [doc](https://docs.example/1)"
    );
    assert_eq!(day.messages[1].reactions[0].label, "👍");
    assert_eq!(day.messages[2].role, HistoryAuthorRole::SelfUser);
    assert_eq!(day.messages[2].reply_to.as_deref(), Some("2"));
    assert_eq!(
        day.messages[2].attachments[0].extracted_text.as_deref(),
        Some("the heron list")
    );
    assert_eq!(
        day.messages[3].attachments[0].extracted_text, None,
        "a path out of the export"
    );
}

/// A Discord data package (JSON and the older CSV form): every message is
/// the user's own, channels are named from `channel.json`, attachment URLs
/// kept.
#[tokio::test]
async fn a_discord_package_is_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let messages = dir.path().join("messages");
    write(
        &messages.join("index.json"),
        r#"{"111": "general in Fixture Guild", "222": null}"#,
    );
    write(
        &messages.join("c111/channel.json"),
        r#"{"id": "111", "type": 0, "name": "general", "guild": {"id": "9", "name": "Fixture Guild"}}"#,
    );
    write(
        &messages.join("c111/messages.json"),
        r#"[{"ID": 5001, "Timestamp": "2026-10-20 08:00:00", "Contents": "heron sighting **confirmed**",
             "Attachments": "https://cdn.discordapp.invalid/attachments/1/2/photo.png"}]"#,
    );
    write(
        &messages.join("222/channel.json"),
        r#"{"id": "222", "type": 1}"#,
    );
    write(
        &messages.join("222/messages.csv"),
        "ID,Timestamp,Contents,Attachments\n6001,2026-10-20 09:00:00.000000+00:00,\"dm, with comma\",\n",
    );
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = ExportAdapter::new(
        DiscordExport,
        dir.path().to_path_buf(),
        "fixture-discord",
        Vec::new(),
    );
    sync_adapter(&store, &adapter, 10).await.expect("sync");
    let all = transcripts(&store, &partition("discord:fixture-discord")).await;
    let general = find(&all, "111/2026-10-20");
    assert_eq!(
        general.conversation.title,
        "#general in Fixture Guild · 2026-10-20"
    );
    assert_eq!(general.messages[0].role, HistoryAuthorRole::SelfUser);
    assert_eq!(general.messages[0].attachments[0].name, "photo.png");
    let dm = find(&all, "222/2026-10-20");
    assert_eq!(dm.messages[0].message.body, "dm, with comma");
}

/// WhatsApp exports in both layouts: multi-line messages, system lines,
/// the user's own messages by name, an attached text file read beside the
/// chat; a later, longer export of the same chat merges without
/// duplicates.
#[tokio::test]
async fn whatsapp_exports_are_read_and_merge() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(
        &dir.path().join("WhatsApp Chat with Fixture Bea.txt"),
        "20/10/2026, 08:00 - Messages and calls are end-to-end encrypted.\n\
         20/10/2026, 08:01 - Fixture Bea: first line\nsecond line\n\
         20/10/2026, 08:02 - Fixture Self: shopping-list.txt (file attached)\n",
    );
    write(
        &dir.path().join("shopping-list.txt"),
        "heron feed\nkestrel nets",
    );
    write(
        &dir.path().join("WhatsApp Chat - Family/_chat.txt"),
        "[20/10/2026, 09:00:00] Fixture Ada: dinner at 7?\n",
    );
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = ExportAdapter::new(
        WhatsappExport,
        dir.path().to_path_buf(),
        "fixture-phone",
        vec!["Fixture Self".to_string()],
    );
    sync_adapter(&store, &adapter, 10).await.expect("sync");
    let all = transcripts(&store, &every_source()).await;
    let bea = find(&all, "Fixture Bea/2026-10-20");
    assert_eq!(bea.messages.len(), 3);
    assert_eq!(bea.messages[0].role, HistoryAuthorRole::Bot);
    assert_eq!(bea.messages[1].message.body, "first line\nsecond line");
    assert_eq!(bea.messages[2].role, HistoryAuthorRole::SelfUser);
    assert_eq!(
        bea.messages[2].attachments[0].extracted_text.as_deref(),
        Some("heron feed\nkestrel nets")
    );
    assert_eq!(find(&all, "Family/2026-10-20").messages.len(), 1);

    // A newer export of the same chat: one more message.
    write(
        &dir.path().join("WhatsApp Chat with Fixture Bea.txt"),
        "20/10/2026, 08:00 - Messages and calls are end-to-end encrypted.\n\
         20/10/2026, 08:01 - Fixture Bea: first line\nsecond line\n\
         20/10/2026, 08:02 - Fixture Self: shopping-list.txt (file attached)\n\
         20/10/2026, 08:05 - Fixture Bea: thanks\n",
    );
    store
        .reopen_sync_cursor(MESSAGES_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    sync_adapter(&store, &adapter, 10).await.expect("re-read the new export");
    let all = transcripts(&store, &every_source()).await;
    assert_eq!(
        find(&all, "Fixture Bea/2026-10-20").messages.len(),
        4,
        "merged, no duplicates"
    );
}

/// Malformed and hostile exports: a directory that is not an export is a
/// malformed-data error; a symbolic link planted in an export is not
/// followed; an unparsable JSON file names the file.
#[tokio::test]
async fn malformed_exports_are_refused() {
    let empty = tempfile::tempdir().expect("tempdir");
    let account = ah_local_db::history::SyncAccount {
        platform: "slack".to_string(),
        account_id: "T0".to_string(),
        label: None,
    };
    for parser in [
        &SlackExport as &dyn ExportParser,
        &DiscordExport,
        &WhatsappExport,
    ] {
        let error = parser.parse(empty.path(), &account, &[]).expect_err("not an export");
        assert!(matches!(error, AdapterError::Malformed { .. }), "{error}");
    }
    let error = TelegramExport.parse(empty.path(), &account, &[]).expect_err("no result.json");
    assert!(matches!(error, AdapterError::Io { .. }), "{error}");

    let broken = tempfile::tempdir().expect("tempdir");
    write(&broken.path().join("channels.json"), "[{\"id\": ");
    let error = SlackExport.parse(broken.path(), &account, &[]).expect_err("broken JSON");
    assert!(error.to_string().contains("channels.json"), "{error}");

    #[cfg(unix)]
    {
        let planted = tempfile::tempdir().expect("tempdir");
        slack_export(planted.path());
        let target = tempfile::tempdir().expect("target");
        write(
            &target.path().join("elsewhere.json"),
            r#"[{"ts": "1792483200.000200", "user": "U0ADA", "text": "planted"}]"#,
        );
        std::os::unix::fs::symlink(
            target.path().join("elsewhere.json"),
            planted.path().join("general/2026-10-22.json"),
        )
        .expect("symlink");
        let error = SlackExport.parse(planted.path(), &account, &[]).expect_err("a link");
        assert!(matches!(error, AdapterError::Io { .. }), "{error}");
        assert!(error.to_string().contains("not a regular file"), "{error}");
    }
}

/// A directory link planted inside an export (an unzipped archive can carry
/// links) is not followed out of the export: a Slack channel directory, a
/// Telegram `files` directory and a Discord `messages` directory that link
/// to a directory elsewhere make the daemon read nothing from there. The
/// final file being a regular file is not enough: every component below the
/// export's root must stay inside it.
#[cfg(unix)]
#[tokio::test]
async fn a_directory_link_out_of_an_export_is_not_followed() {
    let account = ah_local_db::history::SyncAccount {
        platform: "slack".to_string(),
        account_id: "T0".to_string(),
        label: None,
    };
    let outside = tempfile::tempdir().expect("outside");
    write(
        &outside.path().join("2026-10-20.json"),
        r#"[{"ts": "1792483300.000100", "user": "U0ADA", "text": "outside kestrel secret"}]"#,
    );
    write(&outside.path().join("notes.txt"), "outside kestrel secret");
    write(
        &outside.path().join("c333/channel.json"),
        r#"{"id": "333", "type": 1}"#,
    );
    write(
        &outside.path().join("c333/messages.json"),
        r#"[{"ID": 7001, "Timestamp": "2026-10-20 08:00:00", "Contents": "outside kestrel secret"}]"#,
    );
    let leaked = |export: &ah_history_adapters::exports::ParsedExport| {
        serde_json::to_string(&export.conversations)
            .expect("json")
            .contains("outside kestrel secret")
    };

    // Slack: the DM's directory is a link to a directory elsewhere.
    let slack = tempfile::tempdir().expect("slack");
    slack_export(slack.path());
    std::fs::remove_dir_all(slack.path().join("D0DM")).expect("rm");
    std::os::unix::fs::symlink(outside.path(), slack.path().join("D0DM")).expect("symlink");
    match SlackExport.parse(slack.path(), &account, &[]) {
        Ok(export) => assert!(!leaked(&export), "the Slack export read through the link"),
        Err(error) => assert!(
            error.to_string().contains("leads out of the export"),
            "{error}"
        ),
    }

    // Telegram: a message's file sits under `files/`, a link elsewhere.
    let telegram = tempfile::tempdir().expect("telegram");
    std::os::unix::fs::symlink(outside.path(), telegram.path().join("files")).expect("symlink");
    let document = serde_json::json!({
        "name": "Fixture Bea", "type": "personal_chat", "id": 2002,
        "messages": [
            {"id": 1, "type": "message", "date": "2026-10-20T08:01:00", "date_unixtime": "1792483260",
             "from": "Fixture Bea", "from_id": "user2002", "text": "attached",
             "file": "files/notes.txt", "file_name": "notes.txt", "mime_type": "text/plain"}
        ]
    });
    write(&telegram.path().join("result.json"), &document.to_string());
    let export = TelegramExport.parse(telegram.path(), &account, &[]).expect("parse");
    assert_eq!(export.conversations.len(), 1, "the message itself is kept");
    assert!(
        !leaked(&export),
        "the Telegram export read through the link"
    );

    // Discord: the package's `messages` directory is a link elsewhere.
    let discord = tempfile::tempdir().expect("discord");
    std::os::unix::fs::symlink(outside.path(), discord.path().join("messages")).expect("symlink");
    match DiscordExport.parse(discord.path(), &account, &[]) {
        Ok(export) => assert!(
            !leaked(&export),
            "the Discord package read through the link"
        ),
        Err(error) => assert!(
            error.to_string().contains("leads out of the export"),
            "{error}"
        ),
    }
}

/// A parser whose `parse` blocks until a task on the caller's runtime
/// signals it, standing for a large export whose read and parse take long.
struct WaitingParser {
    signal: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl ExportParser for WaitingParser {
    fn platform(&self) -> &'static str {
        "fixture"
    }

    fn parse(
        &self,
        _path: &Path,
        _account: &ah_local_db::history::SyncAccount,
        _self_names: &[String],
    ) -> Result<ah_history_adapters::exports::ParsedExport, AdapterError> {
        let signal = self.signal.lock().map_err(|_| AdapterError::Io {
            platform: "fixture",
            detail: "the signal lock is poisoned".to_string(),
        })?;
        signal.recv_timeout(std::time::Duration::from_secs(5)).map_err(|error| {
            AdapterError::Io {
                platform: "fixture",
                detail: format!(
                    "no task of the runtime ran while the export was parsed ({error}): \
                     the parse held the runtime's worker thread"
                ),
            }
        })?;
        Ok(ah_history_adapters::exports::ParsedExport::default())
    }
}

/// SDS9's bound rule: a sync must not stall the daemon's other requests.
/// Reading and parsing an export runs on tokio's blocking pool, not on the
/// runtime worker that awaits `fetch_page`: on a runtime of one thread, a
/// task spawned beside the sync still runs while the export is parsed (the
/// parser here waits for that task's signal, and fails after a few seconds
/// without it).
#[tokio::test(flavor = "current_thread")]
async fn an_export_is_parsed_off_the_runtime_worker() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let dir = tempfile::tempdir().expect("tempdir");
    let adapter = ExportAdapter::new(
        WaitingParser {
            signal: std::sync::Mutex::new(receiver),
        },
        dir.path().to_path_buf(),
        "F0FIX",
        Vec::new(),
    );
    let other_request = tokio::spawn(async move {
        sender.send(()).expect("the parser waits for the signal");
    });
    let page = adapter.fetch_page(None).await.expect("the parse saw the other task run");
    assert!(page.complete, "an empty export is complete");
    assert!(page.conversations.is_empty());
    other_request.await.expect("the other task ran");
}
