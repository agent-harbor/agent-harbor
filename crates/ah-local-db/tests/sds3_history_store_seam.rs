// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3: the page-encrypted store (`Fts5HistoryStore`) behind the whole
//! `HistoryStore` seam, against the SDS8 store (`EncryptedHistoryStore`) it
//! replaces.
//!
//! Both stores receive the same sync pages through `write_sync_page`, and
//! every read of the seam (`sources`, `conversations`, `search`,
//! `transcript`, `thread`, `sync_cursor`, `reopen_sync_cursor`) must answer
//! the same, so the daemon's history endpoints can move from one to the other
//! without a visible change (`specs/Encrypted-Chat-History-Database.md`
//! § "Page-level encryption of the history database (SDS2, SDS3)", "The seam
//! SDS3 replaces").
//!
//! No mocks: both stores are opened over real SQLite files in temporary
//! directories, the new one keyed with SQLCipher. Every identity, body and
//! account is an invented fixture (`fixture.*@example.invalid`); no test
//! touches a real user database, the real keyring or the real HOME.

use ah_local_db::chat_history::EncryptedChatHistoryStore;
use ah_local_db::history::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, EMAIL_SOURCE, HistoryAuthorRole,
    HistoryMessage, InboundMessage, LLM_CHAT_HISTORY_SOURCE, MESSAGES_SOURCE,
    SESSION_HISTORY_SOURCE, ThreadBounds,
};
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{
    EncryptedHistoryStore, Fts5HistoryStore, HistoryError, HistoryFilter, HistoryStore,
    SyncAccount, SyncPage, Unfiltered, history_database_key,
};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;

const MASTER_KEY: [u8; 32] = [0x5D; 32];

fn slack() -> SyncAccount {
    SyncAccount {
        platform: "slack".to_string(),
        account_id: "T0FIXTURE.U0FIXTURE".to_string(),
        label: Some("fixture-workspace".to_string()),
    }
}

fn gmail() -> SyncAccount {
    SyncAccount {
        platform: "gmail".to_string(),
        account_id: "fixture.ada@example.invalid".to_string(),
        label: Some("fixture.ada@example.invalid".to_string()),
    }
}

fn message(id: &str, author: &str, role: HistoryAuthorRole, body: &str, at: i64) -> HistoryMessage {
    HistoryMessage {
        message: InboundMessage {
            channel_type: "fixture".to_string(),
            platform_message_id: id.to_string(),
            platform_chat_id: "fixture-chat".to_string(),
            platform_user_id: author.to_string(),
            author_display: Some(author.to_string()),
            body: body.to_string(),
            timestamp: at,
            thread_ref: None,
        },
        role,
        platform_time: None,
        edited_at: None,
        reply_to: None,
        reactions: Vec::new(),
        attachments: Vec::new(),
        model: None,
    }
}

/// One invented conversation of `source`. `hour` sets its activity, distinct
/// across the corpus, so the listing order is decided by time alone.
#[allow(clippy::too_many_arguments)]
fn conversation(
    source: &str,
    partition: Option<String>,
    platform: &str,
    platform_id: &str,
    title: &str,
    participants: &[&str],
    bodies: &[&str],
    hour: u32,
) -> ConversationTranscript {
    let messages: Vec<HistoryMessage> = bodies
        .iter()
        .enumerate()
        .map(|(index, body)| {
            message(
                &format!("{}.0", index + 1),
                participants[index % participants.len()],
                if index % 2 == 0 {
                    HistoryAuthorRole::OtherHuman
                } else {
                    HistoryAuthorRole::SelfUser
                },
                body,
                1_792_483_200 + i64::from(hour) * 3600 + index as i64,
            )
        })
        .collect();
    ConversationTranscript {
        conversation: Conversation {
            id: format!("{platform}:{platform_id}"),
            source: source.to_string(),
            partition,
            platform: platform.to_string(),
            platform_conversation_id: Some(platform_id.to_string()),
            unit: ConversationUnit::SlidingWindow,
            title: title.to_string(),
            participants: participants.iter().map(|p| (*p).to_string()).collect(),
            first_activity: Some(format!("2026-10-25T{hour:02}:00:00.000Z")),
            last_activity: Some(format!("2026-10-25T{hour:02}:30:00.000Z")),
            message_count: u32::try_from(messages.len()).expect("small"),
            url: None,
        },
        messages,
    }
}

fn slack_page(conversations: Vec<ConversationTranscript>, position: &str) -> SyncPage {
    SyncPage {
        source: MESSAGES_SOURCE.to_string(),
        partition: Some(slack().partition()),
        account: Some(slack()),
        conversations,
        position: Some(position.to_string()),
        complete: false,
    }
}

fn slack_day(day: &str, title: &str, bodies: &[&str], hour: u32) -> ConversationTranscript {
    conversation(
        MESSAGES_SOURCE,
        Some(slack().partition()),
        "slack",
        &format!("C0GEN/{day}"),
        title,
        &["Fixture Ada", "Fixture Ben"],
        bodies,
        hour,
    )
}

/// The pages of the corpus: a Slack account, a Gmail account and a coding
/// session, with distinct activity times.
fn corpus_pages() -> Vec<SyncPage> {
    vec![
        slack_page(
            vec![
                slack_day(
                    "2026-10-20",
                    "heron wading notes",
                    &["the grey heron stalks a fish", "near the lantern pier"],
                    1,
                ),
                slack_day(
                    "2026-10-21",
                    "sparrow diary",
                    &["a small sparrow near the heron pond"],
                    2,
                ),
                slack_day(
                    "2026-10-22",
                    "lantern festival",
                    &[
                        "bright lanterns over the river",
                        "the festival ends at nine",
                    ],
                    3,
                ),
            ],
            "slack-p1",
        ),
        SyncPage {
            source: EMAIL_SOURCE.to_string(),
            partition: Some(gmail().partition()),
            account: Some(gmail()),
            conversations: vec![
                conversation(
                    EMAIL_SOURCE,
                    Some(gmail().partition()),
                    "gmail",
                    "thread-0001",
                    "Quarterly heron census",
                    &["fixture.ada@example.invalid", "fixture.cy@example.invalid"],
                    &["please count the herons by friday", "counted eleven herons"],
                    4,
                ),
                conversation(
                    EMAIL_SOURCE,
                    Some(gmail().partition()),
                    "gmail",
                    "thread-0002",
                    "Database migration window",
                    &["fixture.ada@example.invalid"],
                    &["we migrate the sqlite database tonight"],
                    5,
                ),
            ],
            position: Some("gmail-p1".to_string()),
            complete: true,
        },
        SyncPage {
            source: SESSION_HISTORY_SOURCE.to_string(),
            partition: None,
            account: None,
            conversations: vec![conversation(
                SESSION_HISTORY_SOURCE,
                None,
                "claude-code",
                "coding-lantern",
                "Fix the lantern renderer",
                &["self", "claude-code"],
                &["the lantern shader flickers on resize", "clamp the alpha"],
                6,
            )],
            position: None,
            complete: true,
        },
    ]
}

struct Pair {
    _dir: tempfile::TempDir,
    legacy: EncryptedHistoryStore,
    sds3: Fts5HistoryStore,
}

/// Both stores, the SDS3 one minting adapter ids with the SDS8 store's key
/// (as the migration arranges), so the two hold the same ids.
async fn pair() -> Pair {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open daemon.sqlite");
    let inner = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the SDS8 store");
    let legacy = EncryptedHistoryStore::new(inner);
    let sds3 = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite");
    sds3.adopt_adapter_id_key(legacy.inner().keys().blind_index_key())
        .await
        .expect("adopt the id key");
    Pair {
        _dir: dir,
        legacy,
        sds3,
    }
}

impl Pair {
    async fn write(&self, page: SyncPage) {
        let a = self.legacy.write_sync_page(page.clone()).await.expect("SDS8 write");
        let b = self.sds3.write_sync_page(page).await.expect("SDS3 write");
        assert_eq!(
            (
                a.source,
                a.partition,
                a.position,
                a.complete,
                a.synced_conversations
            ),
            (
                b.source,
                b.partition,
                b.position,
                b.complete,
                b.synced_conversations
            ),
            "both stores advance the cursor alike"
        );
    }

    fn stores(&self) -> [&dyn HistoryStore; 2] {
        [&self.legacy, &self.sds3]
    }

    async fn listing(&self, filter: &HistoryFilter) -> [Vec<String>; 2] {
        let mut out: [Vec<String>; 2] = Default::default();
        for (slot, store) in out.iter_mut().zip(self.stores()) {
            *slot = store
                .conversations(filter, 100)
                .await
                .expect("list")
                .into_iter()
                .map(|conversation| conversation.id)
                .collect();
        }
        out
    }

    async fn search(&self, raw: &str, filter: &HistoryFilter) -> [Vec<(String, String)>; 2] {
        let query = HistoryQuery::parse(raw).expect(raw);
        let mut out: [Vec<(String, String)>; 2] = Default::default();
        for (slot, store) in out.iter_mut().zip(self.stores()) {
            *slot = store
                .search(&query, filter, 20, &Unfiltered)
                .await
                .expect(raw)
                .hits
                .into_iter()
                .map(|hit| (hit.conversation.id, hit.snippet))
                .collect();
        }
        out
    }
}

fn all() -> HistoryFilter {
    HistoryFilter::of_sources(&[
        LLM_CHAT_HISTORY_SOURCE,
        SESSION_HISTORY_SOURCE,
        MESSAGES_SOURCE,
        EMAIL_SOURCE,
    ])
}

/// Every read of the seam answers the same from both stores: the sources
/// summary, the listing under each filter, the search hits and their
/// snippets, the transcripts and threads, and the cursors.
#[tokio::test]
async fn every_read_of_the_seam_matches_the_sds8_store() {
    let pair = pair().await;
    for page in corpus_pages() {
        pair.write(page).await;
    }

    let [a, b] = [
        pair.legacy.sources(&all()).await.expect("sources"),
        pair.sds3.sources(&all()).await.expect("sources"),
    ];
    assert_eq!(a, b, "the sources summaries match");
    assert_eq!(a.sources.len(), 4, "every requested source is listed");

    let filters = [
        ("all", all()),
        (
            "messages only",
            HistoryFilter::of_sources(&[MESSAGES_SOURCE]),
        ),
        (
            "the gmail partition",
            HistoryFilter {
                partition: Some(gmail().partition()),
                ..all()
            },
        ),
        (
            "a participant",
            HistoryFilter {
                participant: Some("fixture ben".to_string()),
                ..all()
            },
        ),
        (
            "a platform",
            HistoryFilter {
                platform: Some("GMAIL".to_string()),
                ..all()
            },
        ),
        (
            "after an instant",
            HistoryFilter {
                after: Some("2026-10-25T03:00:00Z".parse().expect("instant")),
                ..all()
            },
        ),
        (
            "before an instant",
            HistoryFilter {
                before: Some("2026-10-25T02:10:00Z".parse().expect("instant")),
                ..all()
            },
        ),
        ("no source", HistoryFilter::default()),
    ];
    for (what, filter) in &filters {
        let [a, b] = pair.listing(filter).await;
        assert_eq!(a, b, "the listing under {what} matches");
    }
    let [listed, _] = pair.listing(&all()).await;
    assert_eq!(listed.len(), 6, "the corpus lists whole");

    for raw in [
        "heron",
        "hero*",
        "eron",
        "\"lantern pier\"",
        "lantern festival",
        "sqlite database",
        "absent-word",
    ] {
        for (what, filter) in &filters {
            let [a, b] = pair.search(raw, filter).await;
            assert_eq!(a, b, "the hits of {raw:?} under {what} match");
        }
    }
    let [heron, _] = pair.search("heron", &all()).await;
    assert_eq!(
        heron.len(),
        3,
        "the word search finds the three heron conversations"
    );

    // The transcripts of the adapter sources match field for field. A
    // conversation of Agent Harbor's own sources written through the seam is
    // kept by the SDS8 store as a `chat_sessions` row and read back through
    // that row's columns (`transcript_of`), which rewrites some fields (the
    // unit, the message authors' ids); the SDS3 store keeps the page's
    // transcript as written. Only the history adapters write through the seam
    // in production (`ah_history_adapters::run_sync`), so only their
    // transcripts must match; the own sources' ids, order, counts and hits are
    // compared above.
    let adapter_ids: Vec<&String> = listed
        .iter()
        .filter(|id| id.starts_with("msg-") || id.starts_with("mail-"))
        .collect();
    assert_eq!(adapter_ids.len(), 5, "the five adapter conversations");
    for id in adapter_ids {
        for filter in [all(), HistoryFilter::of_sources(&[EMAIL_SOURCE])] {
            let a = pair.legacy.transcript(id, &filter).await.expect("read");
            let b = HistoryStore::transcript(&pair.sds3, id, &filter).await.expect("read");
            assert_eq!(a, b, "the transcript of {id} matches");
        }
        let a = pair
            .legacy
            .thread(id, "1.0", ThreadBounds::default(), &all())
            .await
            .expect("thread");
        let b = pair
            .sds3
            .thread(id, "1.0", ThreadBounds::default(), &all())
            .await
            .expect("thread");
        assert_eq!(a, b, "the thread of {id} matches");
    }
    assert!(
        HistoryStore::transcript(&pair.sds3, "msg-absent", &all())
            .await
            .expect("read")
            .is_none()
    );

    for (source, partition) in [
        (MESSAGES_SOURCE, Some(slack().partition())),
        (EMAIL_SOURCE, Some(gmail().partition())),
        (SESSION_HISTORY_SOURCE, None),
        (EMAIL_SOURCE, Some("gmail:someone-else".to_string())),
    ] {
        let [a, b] = [
            pair.legacy.sync_cursor(source, partition.as_deref()).await.expect("cursor"),
            pair.sds3.sync_cursor(source, partition.as_deref()).await.expect("cursor"),
        ];
        let strip = |cursor: Option<ah_local_db::history::conversation::SyncCursor>| {
            cursor.map(|c| {
                (
                    c.source,
                    c.partition,
                    c.position,
                    c.complete,
                    c.synced_conversations,
                )
            })
        };
        assert_eq!(
            strip(a),
            strip(b),
            "the cursor of {source} {partition:?} matches"
        );
    }
}

/// An adapter conversation written again merges into the stored one in both
/// stores: a later page that adds a reply to a Slack day keeps one
/// conversation under the same id, with every message, and the cursor counts
/// both pages. A reopened cursor keeps its position in both.
#[tokio::test]
async fn a_rewritten_adapter_conversation_merges_alike() {
    let pair = pair().await;
    pair.write(corpus_pages().remove(0)).await;

    let mut later = slack_day(
        "2026-10-20",
        "heron wading notes",
        &["the grey heron stalks a fish", "near the lantern pier"],
        1,
    );
    later.messages.push(message(
        "3.0",
        "Fixture Cy",
        HistoryAuthorRole::OtherHuman,
        "the kingfisher came back",
        1_792_490_000,
    ));
    later.conversation.participants.push("Fixture Cy".to_string());
    later.conversation.last_activity = Some("2026-10-25T07:00:00.000Z".to_string());
    let mut page = slack_page(vec![later], "slack-p2");
    page.complete = true;
    pair.write(page).await;

    let filter = HistoryFilter::of_sources(&[MESSAGES_SOURCE]);
    let [a, b] = pair.listing(&filter).await;
    assert_eq!(a, b, "the listings match after the merge");
    assert_eq!(a.len(), 3, "the merge keeps one conversation per Slack day");
    let merged_id = &a[0];
    let a = pair
        .legacy
        .transcript(merged_id, &filter)
        .await
        .expect("read")
        .expect("present");
    let b = HistoryStore::transcript(&pair.sds3, merged_id, &filter)
        .await
        .expect("read")
        .expect("present");
    assert_eq!(a, b, "the merged transcripts match");
    assert_eq!(a.messages.len(), 3, "the merge keeps every message");
    let [a, b] = pair.search("kingfisher", &filter).await;
    assert_eq!(a, b, "the new reply is searchable in both");
    assert_eq!(a.len(), 1);

    for store in pair.stores() {
        let cursor = store
            .sync_cursor(MESSAGES_SOURCE, Some(&slack().partition()))
            .await
            .expect("cursor")
            .expect("present");
        assert!(cursor.complete);
        assert_eq!(cursor.synced_conversations, 4, "three, then one");
        store
            .reopen_sync_cursor(MESSAGES_SOURCE, Some(&slack().partition()))
            .await
            .expect("reopen");
        let reopened = store
            .sync_cursor(MESSAGES_SOURCE, Some(&slack().partition()))
            .await
            .expect("cursor")
            .expect("present");
        assert!(!reopened.complete, "a reopened cursor is incomplete");
        assert_eq!(
            reopened.position.as_deref(),
            Some("slack-p2"),
            "and keeps its position"
        );
    }
}

/// Both stores refuse the same pages with the same error, and write nothing
/// of a refused page.
#[tokio::test]
async fn both_stores_refuse_the_same_pages() {
    let pair = pair().await;
    let foreign_platform = {
        let mut page = slack_page(
            vec![conversation(
                MESSAGES_SOURCE,
                Some(slack().partition()),
                "discord",
                "D0FOREIGN",
                "a foreign channel",
                &["Fixture Ada"],
                &["not slack"],
                1,
            )],
            "p",
        );
        page.complete = true;
        page
    };
    let no_account = SyncPage {
        account: None,
        ..slack_page(vec![], "p")
    };
    let wrong_partition = SyncPage {
        partition: Some("slack:another".to_string()),
        ..slack_page(vec![], "p")
    };
    let coding_with_account = SyncPage {
        source: SESSION_HISTORY_SOURCE.to_string(),
        partition: None,
        account: Some(slack()),
        conversations: Vec::new(),
        position: None,
        complete: true,
    };
    let unknown_source = SyncPage {
        source: "unknown-source".to_string(),
        ..slack_page(vec![], "p")
    };
    let missing_platform_id = {
        let mut day = slack_day("2026-10-20", "t", &["b"], 1);
        day.conversation.platform_conversation_id = None;
        slack_page(vec![day], "p")
    };
    for (what, page) in [
        ("a foreign platform's conversation", foreign_platform),
        ("an adapter page without its account", no_account),
        ("an adapter page in another partition", wrong_partition),
        ("a coding page with an account", coding_with_account),
        ("an unknown source", unknown_source),
        (
            "an adapter conversation without its platform id",
            missing_platform_id,
        ),
    ] {
        let a = pair.legacy.write_sync_page(page.clone()).await.expect_err(what);
        let b = pair.sds3.write_sync_page(page).await.expect_err(what);
        let kind = |error: &HistoryError| match error {
            HistoryError::InvalidPage(_) => "invalid-page",
            HistoryError::UnsupportedSource(_) => "unsupported-source",
            _ => "other",
        };
        assert_eq!(kind(&a), kind(&b), "{what}: {a} / {b}");
        assert_ne!(kind(&a), "other", "{what}: {a}");
    }
    let [a, b] = pair.listing(&all()).await;
    assert!(
        a.is_empty() && b.is_empty(),
        "no refused page wrote anything"
    );
}

/// A search whose matches exceed the candidate cap decodes only the most
/// recently active candidates, as the SDS8 store caps its blind-index
/// candidates, and a listing stops at the scan cap.
#[tokio::test]
async fn the_decode_caps_bound_reads() {
    let pair = pair().await;
    let days: Vec<ConversationTranscript> = (0..6)
        .map(|n| slack_day(&format!("2026-10-{n:02}"), "heron day", &["heron"], n + 1))
        .collect();
    pair.write(slack_page(days, "p")).await;
    let capped = pair.sds3.clone().with_caps(2, 3);
    let filter = HistoryFilter::of_sources(&[MESSAGES_SOURCE]);
    let hits = capped
        .search(
            &HistoryQuery::parse("heron").expect("query"),
            &filter,
            20,
            &Unfiltered,
        )
        .await
        .expect("search")
        .hits;
    assert_eq!(hits.len(), 2, "the candidate cap bounds a search");
    let newest: Vec<String> = pair.listing(&filter).await[1].iter().take(2).cloned().collect();
    let mut found: Vec<String> = hits.into_iter().map(|hit| hit.conversation.id).collect();
    found.sort();
    let mut expected = newest;
    expected.sort();
    assert_eq!(
        found, expected,
        "the cap keeps the most recently active candidates"
    );
    assert_eq!(
        capped.conversations(&filter, 100).await.expect("list").len(),
        3,
        "the scan cap bounds a listing"
    );
}
