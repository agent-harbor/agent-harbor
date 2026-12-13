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
use support::{StoreFixture, every_source, find, meter, partition, transcripts};
// The tests that read hundreds of MiB need sparse files, which `set_len`
// makes on the Unix file systems; NTFS would reserve the whole size.
#[cfg(unix)]
use support::sparse;

/// Every allocation of this binary is counted per thread, so a test can read
/// what a synchronous parse held ([`meter::measure`]).
#[global_allocator]
static METER: meter::Meter = meter::Meter;

#[cfg(unix)]
const MIB: u64 = 1024 * 1024;

fn account(platform: &str) -> ah_local_db::history::SyncAccount {
    ah_local_db::history::SyncAccount {
        platform: platform.to_string(),
        account_id: "fixture".to_string(),
        label: None,
    }
}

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

/// The sparse attachments of [`a_huge_attachment_is_read_only_up_to_its_bound`]
/// in `dir`: two text files whose start is text and the rest a hole (600 MiB,
/// above the 512 MiB bound of an export's own files, and 500 MiB, below it),
/// and a 500 MiB video.
#[cfg(unix)]
fn huge_attachments(dir: &Path) {
    sparse(
        &dir.join("log-600m.txt"),
        b"heron log: kestrel at dawn\n",
        600 * MIB,
    );
    sparse(
        &dir.join("notes-500m.txt"),
        b"notes: heron feed\n",
        500 * MIB,
    );
    sparse(
        &dir.join("clip-500m.mp4"),
        b"\x00\x00\x00\x18ftypmp42",
        500 * MIB,
    );
}

/// What a parse of the [`huge_attachments`] must come to: the text of each
/// text file's start, nothing of the video, and no more read (Linux) or
/// held than the two text files' first MiB and change.
#[cfg(unix)]
fn check_huge_attachments(
    platform: &str,
    (export, read, held): (
        Result<ah_history_adapters::exports::ParsedExport, AdapterError>,
        Option<u64>,
        isize,
    ),
) {
    let bound = ah_history_adapters::attachments::MAX_ATTACHMENT_BYTES as u64;
    if let Some(read) = read {
        assert!(
            read <= 2 * bound + 64 * 1024,
            "{platform}: {read} bytes read; at most the first {bound} of each text file and the export"
        );
    }
    assert!(
        held <= 8 * 1024 * 1024,
        "{platform}: {held} bytes held at once; the attachments must not be read whole"
    );
    let export = export.unwrap_or_else(|error| panic!("{platform}: {error}"));
    let attachments: Vec<_> = export
        .conversations
        .iter()
        .flat_map(|conversation| &conversation.messages)
        .flat_map(|message| &message.attachments)
        .map(|attachment| {
            (
                attachment.name.as_str(),
                attachment.extracted_text.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        attachments,
        [
            ("log-600m.txt", Some("heron log: kestrel at dawn")),
            ("notes-500m.txt", Some("notes: heron feed")),
            ("clip-500m.mp4", None),
        ],
        "{platform}: the text of each text file's first MiB, nothing of the video"
    );
}

/// An attachment is read for its text only when its name or type says it
/// is text, and then only up to its bound (SDS9: "at most 1 MiB read and 64
/// KiB kept", `specs/Sensitive-Data-Sources.md`): a 600 MiB text file still
/// gives the text of its start, a 500 MiB one is not read whole, and a 500
/// MiB video is not read at all, in a Telegram and a WhatsApp export. The
/// bytes read (Linux) and the memory the parse held stay within a few MiB.
/// The files are sparse, so the test writes almost nothing.
#[cfg(unix)]
#[test]
fn a_huge_attachment_is_read_only_up_to_its_bound() {
    let telegram = tempfile::tempdir().expect("telegram");
    huge_attachments(&telegram.path().join("files"));
    let message = |id: u32, name: &str, media: &str| {
        serde_json::json!({
            "id": id, "type": "message", "date": "2026-10-20T08:01:00",
            "date_unixtime": (1_792_483_260 + id).to_string(), "from": "Fixture Bea",
            "from_id": "user2002", "text": "attached", "file": format!("files/{name}"),
            "file_name": name, "mime_type": media
        })
    };
    let document = serde_json::json!({
        "name": "Fixture Bea", "type": "personal_chat", "id": 2002,
        "messages": [
            message(1, "log-600m.txt", "text/plain"),
            message(2, "notes-500m.txt", "text/plain"),
            message(3, "clip-500m.mp4", "video/mp4"),
        ]
    });
    write(&telegram.path().join("result.json"), &document.to_string());
    check_huge_attachments(
        "telegram",
        meter::measure(|| TelegramExport.parse(telegram.path(), &account("telegram"), &[])),
    );

    let whatsapp = tempfile::tempdir().expect("whatsapp");
    huge_attachments(whatsapp.path());
    write(
        &whatsapp.path().join("WhatsApp Chat with Fixture Bea.txt"),
        "20/10/2026, 08:01 - Fixture Bea: log-600m.txt (file attached)\n\
         20/10/2026, 08:02 - Fixture Bea: notes-500m.txt (file attached)\n\
         20/10/2026, 08:03 - Fixture Bea: clip-500m.mp4 (file attached)\n",
    );
    check_huge_attachments(
        "whatsapp",
        meter::measure(|| WhatsappExport.parse(whatsapp.path(), &account("whatsapp"), &[])),
    );
}

/// The bound on an export's entries holds for the whole export, not for each
/// of its directories ("an export of more than `MAX_EXPORT_FILES` files is
/// refused", `ah_history_adapters::exports`): a WhatsApp export and a Slack
/// export whose two folders each hold half the bound and one more entry are
/// refused, though neither folder passes the bound; with exactly the bound
/// in all, the WhatsApp export is read.
#[test]
fn the_entry_bound_counts_the_whole_export() {
    use ah_history_adapters::exports::MAX_EXPORT_FILES;
    let dir = tempfile::tempdir().expect("tempdir");
    // Two folders, each both a WhatsApp chat folder (`_chat.txt` and its
    // media) and a Slack channel's directory.
    write(
        &dir.path().join("channels.json"),
        r#"[{"id": "C0GEN", "name": "general"}, {"id": "C0RND", "name": "random"}]"#,
    );
    for folder in ["general", "random"] {
        let folder = dir.path().join(folder);
        write(
            &folder.join("_chat.txt"),
            "20/10/2026, 08:00 - Fixture Bea: the heron landed\n",
        );
        for n in 0..MAX_EXPORT_FILES / 2 {
            std::fs::File::create(folder.join(format!("IMG-{n:06}.jpg"))).expect("media");
        }
    }
    // WhatsApp lists the root (3 entries) and both folders (half the bound
    // and one each); Slack lists both channel folders.
    for parser in [&WhatsappExport as &dyn ExportParser, &SlackExport] {
        let error = parser
            .parse(dir.path(), &account(parser.platform()), &[])
            .expect_err("more entries in all than the bound");
        assert!(
            matches!(error, AdapterError::Io { .. })
                && error.to_string().contains(&format!("more than {MAX_EXPORT_FILES} entries")),
            "{}: {error}",
            parser.platform()
        );
    }
    // Exactly the bound in all, as WhatsApp counts: read.
    for n in 0..5 {
        std::fs::remove_file(dir.path().join(format!("random/IMG-{n:06}.jpg"))).expect("rm");
    }
    let export = WhatsappExport
        .parse(dir.path(), &account("whatsapp"), &[])
        .expect("an export of exactly the bound is read");
    assert_eq!(export.conversations.len(), 2, "both chats");
}

/// One parse of a chat file that a writer grows past `MAX_EXPORT_FILE_BYTES`
/// while it is parsed, checked: nothing past the bound is read (Linux) or
/// kept. The writer grows the 128 MiB sparse file with a line far past the
/// bound and then one just under it, as soon as the parse (this thread) has
/// read 1 MiB more (Linux; only the chat file's read reaches that, so its
/// length was checked by then and most of it is still to read), or once
/// 2 ms have passed (everywhere; it lands inside a read that takes the whole
/// file in one call). Whether the parse refused the file as one that grew
/// while it was read: `false` when the writer came before the length was
/// checked or after the read.
#[cfg(unix)]
fn parse_while_it_grows() -> bool {
    use ah_history_adapters::exports::MAX_EXPORT_FILE_BYTES;
    use std::os::unix::fs::FileExt as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().expect("tempdir");
    let chat = dir.path().join("WhatsApp Chat with Fixture Bea.txt");
    sparse(
        &chat,
        b"20/10/2026, 08:00 - Fixture Bea: the heron landed\n",
        128 * MIB,
    );
    let grower = std::fs::OpenOptions::new().write(true).open(&chat).expect("open");
    let parsed = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    #[cfg(target_os = "linux")]
    let (reader, from) = (meter::thread_io(), meter::thread_read_bytes());
    let due = move || {
        #[cfg(target_os = "linux")]
        let read_enough = meter::read_bytes(&reader) >= from + MIB;
        #[cfg(not(target_os = "linux"))]
        let read_enough = false;
        read_enough || start.elapsed() >= Duration::from_millis(2)
    };
    let writer = {
        let parsed = Arc::clone(&parsed);
        std::thread::spawn(move || {
            // Spinning, to land as early as it can; a parse that ended
            // first ends the wait.
            while !due() && !parsed.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            // Past the bound first: from then on the file is too large,
            // however far the parse has read.
            grower
                .write_all_at(
                    b"\n20/10/2026, 08:05 - Fixture Bea: past the bound\n",
                    MAX_EXPORT_FILE_BYTES + 64 * MIB,
                )
                .expect("grow past the bound");
            grower
                .write_all_at(
                    b"\n20/10/2026, 08:04 - Fixture Bea: within the bound\n",
                    MAX_EXPORT_FILE_BYTES - MIB,
                )
                .expect("grow under the bound");
        })
    };
    let (outcome, read, _) =
        meter::measure(|| WhatsappExport.parse(&chat, &account("whatsapp"), &[]));
    parsed.store(true, Ordering::Release);
    writer.join().expect("writer");
    if let Some(read) = read {
        assert!(
            read <= MAX_EXPORT_FILE_BYTES + MIB,
            "{read} bytes read; at most the bound and one byte of the chat file"
        );
    }
    match outcome {
        Err(error) => {
            let text = error.to_string();
            let grew = text.contains("while it was read");
            assert!(
                matches!(error, AdapterError::Io { .. })
                    && (grew || text.contains("is larger than")),
                "{text}"
            );
            grew
        }
        // The writer came after the read: only what the file held then.
        Ok(export) => {
            let kept = serde_json::to_string(&export.conversations).expect("json");
            assert!(
                !kept.contains("past the bound") && !kept.contains("within the bound"),
                "the chat file was read past the length it had when it was checked"
            );
            false
        }
    }
}

/// An export file is bounded by its read, not by a size checked before it:
/// a chat file that grows past `MAX_EXPORT_FILE_BYTES` after the parse has
/// checked its length, while the parse reads it, is refused, and nothing
/// past the bound is read (Linux) or kept ([`parse_while_it_grows`]). The
/// writer can still be scheduled too late, so on Linux the parse is tried up
/// to five times, stopping at the first that saw the growth (each reads
/// about 512 MiB), and one must; elsewhere one parse, whichever way the race
/// went.
#[cfg(unix)]
#[test]
fn an_export_file_that_grows_after_its_size_check_is_not_read_past_the_bound() {
    let attempts = if cfg!(target_os = "linux") { 5 } else { 1 };
    let grew = (0..attempts).any(|_| parse_while_it_grows());
    assert!(
        grew || !cfg!(target_os = "linux"),
        "in {attempts} parses the chat file never grew while it was read: the writer came too late each time"
    );
}
