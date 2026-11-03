// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The history store (SDS8) against the real row-encrypted store on real
//! SQLite files in temporary directories, and the real FTS5 engine.
//!
//! Mock justification: `PagedAdapter` is the deterministic test double the
//! adapter contract asks every history adapter to ship
//! (`specs/External-Conversation-Routing.md` § "Adapter mock impl contract");
//! the sources of this milestone have no remote platform to page through.
//! `MaskFixtureSecret` stands in for the daemon's masking, which lives in
//! `ah-rest-server` (a crate that depends on this one); what is under test is
//! that the store indexes and quotes only the filtered text, and the real
//! masking is tested through the daemon in `ah-rest-server`'s
//! `tests/history_delivery.rs`. Every identity and secret is an invented
//! fixture.

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;
use crate::chat_history::{CodingSessionIndexInput, SymmetricKey};
use crate::{Database, PoolConfig};

const KEY: [u8; 32] = [0x5D; 32];
const ACCOUNT: &str = "fixture.user@example.invalid";
const OTHER_ACCOUNT: &str = "fixture.other@example.invalid";
/// An invented credential in a conversation.
const SECRET: &str = "fixture-secret-0f9e8d7c6b5a4f3e";

struct Fixture {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        Self { _dir: dir, path }
    }

    async fn open(&self) -> EncryptedHistoryStore {
        let db = Database::open_sqlite_path(&self.path, &PoolConfig::default())
            .await
            .expect("open the fixture database");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(KEY),
        )
        .await
        .expect("open the history store");
        EncryptedHistoryStore::new(store)
    }
}

/// The account a backfill provider's chat must carry
/// (`specs/Chat-History-Sync-State.md` §4.1, §4.4 invariant 1): an invented
/// provider account id of the provider's shape, derived from `label` so
/// two labels are two accounts; `None` for any other provider.
fn fixture_account(provider: &str, label: &str) -> Option<crate::ChatSessionAccount> {
    let hex: String = label
        .bytes()
        .chain(std::iter::repeat(0))
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();
    let id = match provider {
        "chatgpt" => format!("user-{}", &hex[..24]),
        "claude" | "grok" => format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        ),
        "gemini" => hex.bytes().take(16).map(|b| char::from(b'0' + b % 10)).collect(),
        _ => return None,
    };
    Some(crate::ChatSessionAccount {
        account_key: format!("id:{id}"),
        label: Some(label.to_string()),
    })
}

fn chat(
    id: &str,
    provider: &str,
    account: &str,
    title: &str,
    turns: &[(&str, ChatRole)],
    updated: &str,
) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("account_email".to_string(), account.to_string());
    UpsertChatSessionRequest {
        session_id: id.to_string(),
        provider: provider.to_string(),
        profile_name: "fixture-profile".to_string(),
        provider_conversation_id: Some(format!("c-{id}")),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-10-20T08:00:00Z".to_string(),
        updated_at: updated.to_string(),
        payload: ChatConversationPayload {
            title: title.to_string(),
            provider_url: Some(format!("https://chat.example.invalid/c/{id}")),
            model: Some("fixture-model".to_string()),
            turns: turns
                .iter()
                .enumerate()
                .map(|(i, (content, role))| ChatTurn {
                    turn_index: i as u32,
                    role: role.clone(),
                    content: (*content).to_string(),
                    created_at: Some("2026-10-20T08:00:00Z".to_string()),
                    model: None,
                    citations: Vec::new(),
                })
                .collect(),
            extra_metadata,
        },
        source: None,
        account: fixture_account(provider, account),
    }
}

/// Two LLM chats on two accounts and a coding session: the corpus of the
/// search tests.
async fn seed(store: &EncryptedHistoryStore) {
    let inner = store.inner();
    inner
        .upsert_session(&chat(
            "chat-heron",
            "chatgpt",
            ACCOUNT,
            "Birdwatching log",
            &[
                (
                    "Where did we see the slate heron last spring?",
                    ChatRole::User,
                ),
                (
                    "By the north lantern pier, near the reeds.",
                    ChatRole::Assistant,
                ),
            ],
            "2026-10-24T08:00:00Z",
        ))
        .await
        .expect("seed chat");
    inner
        .upsert_session(&chat(
            "chat-key",
            "claude",
            OTHER_ACCOUNT,
            "Deploy credentials",
            &[
                (
                    &format!("the deploy token is {SECRET} keep it safe"),
                    ChatRole::User,
                ),
                (
                    "Store the deploy token in the vault, not in the repo.",
                    ChatRole::Assistant,
                ),
            ],
            "2026-10-22T08:00:00Z",
        ))
        .await
        .expect("seed chat");
    inner
        .index_coding_session(&CodingSessionIndexInput {
            session_id: "coding-lantern".to_string(),
            task_id: Some("task-lantern".to_string()),
            agent_name: "claude-code".to_string(),
            model: None,
            title: "Fix the lantern renderer".to_string(),
            working_dir: Some("/workspace/fixture".to_string()),
            ahr_path: None,
            created_at: "2026-10-23T08:00:00Z".to_string(),
            updated_at: "2026-10-23T09:00:00Z".to_string(),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: "The lantern shader flickers on resize; NEAR(alpha beta) is a literal."
                    .to_string(),
                created_at: Some("2026-10-23T08:00:00Z".to_string()),
                model: None,
                citations: Vec::new(),
            }],
        })
        .await
        .expect("seed coding session");
}

fn both() -> HistoryFilter {
    HistoryFilter::of_sources(HISTORY_MODEL_SOURCES)
}

async fn search(store: &EncryptedHistoryStore, raw: &str, filter: &HistoryFilter) -> Vec<String> {
    let query = HistoryQuery::parse(raw).expect(raw);
    store
        .search(&query, filter, 20, &Unfiltered)
        .await
        .expect(raw)
        .hits
        .into_iter()
        .map(|hit| hit.conversation.id)
        .collect()
}

/// One search spans both sources, and the filters (source, partition,
/// participant, platform, time) narrow it; a filter without sources admits
/// nothing.
#[tokio::test]
async fn one_fts5_search_spans_the_sources_and_filters_narrow_it() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    seed(&store).await;

    let hits = search(&store, "lantern", &both()).await;
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert!(
        hits.contains(&"chat-heron".to_string()) && hits.contains(&"coding-lantern".to_string())
    );

    let only_chats = HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE]);
    assert_eq!(search(&store, "lantern", &only_chats).await, ["chat-heron"]);
    let only_coding = HistoryFilter::of_sources(&[SESSION_HISTORY_SOURCE]);
    assert_eq!(
        search(&store, "lantern", &only_coding).await,
        ["coding-lantern"]
    );
    assert!(search(&store, "lantern", &HistoryFilter::default()).await.is_empty());

    let partition = HistoryFilter {
        partition: Some(format!("claude:{OTHER_ACCOUNT}")),
        ..both()
    };
    assert_eq!(search(&store, "deploy", &partition).await, ["chat-key"]);
    let wrong_partition = HistoryFilter {
        partition: Some(format!("chatgpt:{OTHER_ACCOUNT}")),
        ..both()
    };
    assert!(search(&store, "deploy", &wrong_partition).await.is_empty());
    let participant = HistoryFilter {
        participant: Some("FIXTURE.USER".to_string()),
        ..both()
    };
    assert_eq!(search(&store, "heron", &participant).await, ["chat-heron"]);
    let platform = HistoryFilter {
        platform: Some("Claude-Code".to_string()),
        ..both()
    };
    assert_eq!(
        search(&store, "lantern", &platform).await,
        ["coding-lantern"]
    );
    let after = HistoryFilter {
        after: parse_chat_timestamp("2026-10-23T12:00:00Z"),
        ..both()
    };
    assert_eq!(search(&store, "lantern", &after).await, ["chat-heron"]);
    let before = HistoryFilter {
        before: parse_chat_timestamp("2026-10-19T00:00:00Z"),
        ..both()
    };
    assert!(search(&store, "lantern", &before).await.is_empty());

    // Words, phrases, prefixes and substrings.
    assert_eq!(
        search(&store, "\"slate heron\"", &both()).await,
        ["chat-heron"]
    );
    assert!(search(&store, "\"heron slate\"", &both()).await.is_empty());
    assert_eq!(search(&store, "birdwatch*", &both()).await, ["chat-heron"]);
    assert_eq!(
        search(&store, "ntern pie", &both()).await,
        ["chat-heron"],
        "substring"
    );
    assert!(
        search(&store, "heron renderer", &both()).await.is_empty(),
        "every term must match"
    );

    // Ranked: the title match ranks first.
    let query = HistoryQuery::parse("lantern").expect("parse");
    let outcome = store.search(&query, &both(), 10, &Unfiltered).await.expect("search");
    assert_eq!(
        outcome.hits[0].conversation.id, "coding-lantern",
        "{:?}",
        outcome.hits
    );
    assert!(outcome.hits[0].score >= outcome.hits[1].score);
    let heron = outcome
        .hits
        .iter()
        .find(|hit| hit.conversation.id == "chat-heron")
        .expect("hit");
    assert_eq!(heron.matched_message.as_deref(), Some("1"));
    assert!(
        heron.snippet.contains("north lantern pier"),
        "{}",
        heron.snippet
    );
    assert_eq!(
        heron.conversation.partition.as_deref(),
        Some(format!("chatgpt:{ACCOUNT}").as_str())
    );
    assert_eq!(heron.conversation.source, LLM_CHAT_HISTORY_SOURCE);
}

/// FTS query escaping and injection, against the real engine: operators and
/// SQL in a query are literal words, so they neither error nor widen the
/// match.
#[tokio::test]
async fn fts5_operators_and_sql_in_a_query_are_literal() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    seed(&store).await;

    // A column filter would match the title "Birdwatching log" alone; as
    // literal text it is the phrase "title birdwatching", which no
    // conversation contains.
    assert!(search(&store, "title:birdwatching", &both()).await.is_empty());
    assert!(search(&store, "{title}:heron", &both()).await.is_empty());
    // `OR` would admit either word; literal, it must appear too.
    assert!(search(&store, "heron OR renderer", &both()).await.is_empty());
    // `NOT` would exclude; literal, the text must contain "not".
    assert!(search(&store, "heron NOT pier", &both()).await.is_empty());
    assert_eq!(
        search(&store, "deploy NOT", &both()).await,
        ["chat-key"],
        "literal not"
    );
    // `NEAR(…)` is the words near, alpha, beta, which the coding session has.
    assert_eq!(
        search(&store, "NEAR(alpha beta)", &both()).await,
        ["coding-lantern"]
    );
    for hostile in [
        "heron'); DROP TABLE chat_sessions; --",
        "\" OR 1=1 --",
        "\"unterminated heron",
        "^heron",
        "heron*)",
        "*",
        "\"\"\"\"heron",
    ] {
        match HistoryQuery::parse(hostile) {
            Ok(query) => {
                store
                    .search(&query, &both(), 10, &Unfiltered)
                    .await
                    .unwrap_or_else(|error| panic!("{hostile}: {error}"));
            }
            Err(HistoryError::InvalidQuery(_)) => {}
            Err(other) => panic!("{hostile}: {other}"),
        }
    }
    assert_eq!(
        search(&store, "\"unterminated heron", &both()).await,
        Vec::<String>::new()
    );
    // The store is intact.
    assert_eq!(
        store.conversations(&both(), 10).await.expect("list").len(),
        3
    );
}

/// Content passes through the filter before it is indexed: a masked secret
/// can be neither found nor quoted, and the number of masked secrets is
/// reported.
#[tokio::test]
async fn masked_content_is_neither_matched_nor_quoted() {
    struct MaskFixtureSecret;
    impl ContentFilter for MaskFixtureSecret {
        fn apply(&self, text: &str) -> (String, usize) {
            let count = text.matches(SECRET).count();
            (text.replace(SECRET, "[masked: secret]"), count)
        }
    }
    let fixture = Fixture::new();
    let store = fixture.open().await;
    seed(&store).await;

    let query = HistoryQuery::parse("deploy token").expect("parse");
    let outcome = store.search(&query, &both(), 10, &MaskFixtureSecret).await.expect("search");
    assert_eq!(outcome.hits.len(), 1);
    assert!(outcome.masked >= 1);
    assert!(
        !outcome.hits[0].snippet.contains(SECRET),
        "{}",
        outcome.hits[0].snippet
    );
    assert!(
        outcome.hits[0].snippet.contains("[masked: secret]"),
        "{}",
        outcome.hits[0].snippet
    );

    for probe in [
        "fixture-secret-0f9e8d7c6b5a4f3e",
        "0f9e8d7c6b5a4f3e",
        "secret-0f9e",
    ] {
        let query = HistoryQuery::parse(probe).expect(probe);
        let outcome = store.search(&query, &both(), 10, &MaskFixtureSecret).await.expect(probe);
        assert!(outcome.hits.is_empty(), "{probe} found the masked secret");
    }
}

/// A conversation is returned only when the filter admits it, also by id;
/// threads are cut around their anchor.
#[tokio::test]
async fn transcripts_and_threads_honour_the_filter() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    seed(&store).await;

    let transcript = store.transcript("chat-heron", &both()).await.expect("read").expect("present");
    assert_eq!(transcript.messages.len(), 2);
    assert_eq!(transcript.messages[0].role, HistoryAuthorRole::SelfUser);
    assert_eq!(transcript.messages[1].role, HistoryAuthorRole::Llm);
    assert_eq!(transcript.messages[0].message.platform_user_id, ACCOUNT);
    assert_eq!(transcript.conversation.participants, [ACCOUNT, "chatgpt"]);
    let coding_only = HistoryFilter::of_sources(&[SESSION_HISTORY_SOURCE]);
    assert!(store.transcript("chat-heron", &coding_only).await.expect("read").is_none());
    assert!(store.transcript("no-such-id", &both()).await.expect("read").is_none());

    let thread = store
        .thread(
            "chat-heron",
            "1",
            ThreadBounds::clamped(Some(0), Some(0)),
            &both(),
        )
        .await
        .expect("thread")
        .expect("present");
    assert_eq!(thread.messages.len(), 1);
    assert!(thread.more_before && !thread.more_after);
    assert!(
        store
            .thread("chat-heron", "7", ThreadBounds::default(), &both())
            .await
            .expect("thread")
            .is_none()
    );
    assert!(
        store
            .thread("chat-heron", "1", ThreadBounds::default(), &coding_only)
            .await
            .expect("thread")
            .is_none()
    );
}

/// The sources summary counts conversations per source and partition from
/// the plaintext columns.
#[tokio::test]
async fn sources_are_summarized_per_partition() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    seed(&store).await;
    // Every readable source is listed, the empty adapter sources too (SDS9).
    let every = store.sources(&both()).await.expect("sources").sources;
    assert_eq!(every.len(), HISTORY_MODEL_SOURCES.len());
    assert!(
        every
            .iter()
            .filter(|s| ah_domain_types::conversation::ADAPTER_SOURCES.contains(&s.source.as_str()))
            .all(|s| s.conversations == 0 && s.partitions.is_empty())
    );
    let sources = store.sources(&both_but_messages()).await.expect("sources").sources;
    assert_eq!(sources.len(), 2);
    let chats = &sources[0];
    assert_eq!(chats.source, LLM_CHAT_HISTORY_SOURCE);
    assert_eq!(chats.conversations, 2);
    assert_eq!(
        chats.partitions,
        [
            HistoryPartitionSummary {
                partition: format!("chatgpt:{ACCOUNT}"),
                conversations: 1
            },
            HistoryPartitionSummary {
                partition: format!("claude:{OTHER_ACCOUNT}"),
                conversations: 1
            },
        ]
    );
    assert_eq!(sources[1].source, SESSION_HISTORY_SOURCE);
    assert_eq!(sources[1].conversations, 1);
    let narrowed = store
        .sources(&HistoryFilter::of_sources(&[SESSION_HISTORY_SOURCE]))
        .await
        .expect("sources");
    assert_eq!(narrowed.sources.len(), 1);
    assert!(
        store
            .sources(&HistoryFilter::default())
            .await
            .expect("sources")
            .sources
            .is_empty()
    );
}

/// An adapter's pages, recorded by the position each fetch started from.
struct PagedAdapter {
    pages: Vec<Vec<ConversationTranscript>>,
    asked: Mutex<Vec<Option<String>>>,
    fail_at: Option<usize>,
}

#[async_trait::async_trait]
impl HistoryAdapter for PagedAdapter {
    fn source(&self) -> &str {
        LLM_CHAT_HISTORY_SOURCE
    }
    fn partition(&self) -> Option<&str> {
        Some("fixturechat:fixture.user@example.invalid")
    }
    async fn fetch_page(&self, position: Option<&str>) -> Result<AdapterPage, String> {
        self.asked.lock().expect("lock").push(position.map(str::to_string));
        let index = match position {
            None => 0,
            Some(position) => position
                .strip_prefix("after-page-")
                .and_then(|n| n.parse::<usize>().ok())
                .ok_or_else(|| format!("unknown position {position}"))?,
        };
        if self.fail_at == Some(index) {
            return Err("the fixture platform is unreachable".to_string());
        }
        Ok(AdapterPage {
            conversations: self.pages.get(index).cloned().unwrap_or_default(),
            next_position: Some(format!("after-page-{}", index + 1)),
            complete: index + 1 >= self.pages.len(),
        })
    }
}

fn adapter_conversation(n: usize) -> ConversationTranscript {
    let id = format!("fixturechat-{n}");
    let partition = "fixturechat:fixture.user@example.invalid".to_string();
    let message = |i: usize, role: HistoryAuthorRole, body: &str| {
        let platform_time = format!("2026-10-2{}T08:00:0{i}.000Z", n % 10);
        let timestamp = parse_chat_timestamp(&platform_time).map_or(0, |at| at.timestamp());
        HistoryMessage {
            message: InboundMessage {
                channel_type: "fixturechat".to_string(),
                platform_message_id: format!("m{i}"),
                platform_chat_id: id.clone(),
                platform_user_id: match role {
                    HistoryAuthorRole::SelfUser => ACCOUNT.to_string(),
                    HistoryAuthorRole::OtherHuman => "fixture-colleague".to_string(),
                    _ => "fixturechat".to_string(),
                },
                author_display: (role == HistoryAuthorRole::OtherHuman)
                    .then(|| "Fixture Colleague".to_string()),
                body: body.to_string(),
                timestamp,
                thread_ref: None,
            },
            role,
            platform_time: Some(platform_time),
            edited_at: (i == 1).then(|| "2026-10-25T09:00:00.000Z".to_string()),
            reply_to: (i == 1).then(|| "m0".to_string()),
            reactions: if i == 1 {
                vec![HistoryReaction {
                    label: "+1".to_string(),
                    count: 3,
                }]
            } else {
                Vec::new()
            },
            attachments: if i == 0 {
                vec![HistoryAttachment {
                    name: "notes.txt".to_string(),
                    media_type: Some("text/plain".to_string()),
                    url: None,
                    extracted_text: Some("the attached kestrel notes".to_string()),
                }]
            } else {
                Vec::new()
            },
            model: None,
        }
    };
    ConversationTranscript {
        conversation: Conversation {
            id: id.clone(),
            source: LLM_CHAT_HISTORY_SOURCE.to_string(),
            partition: Some(partition),
            platform: "fixturechat".to_string(),
            platform_conversation_id: Some(format!("p-{n}")),
            unit: ConversationUnit::BoundedThread,
            title: format!("Fixture thread {n}"),
            participants: vec![
                ACCOUNT.to_string(),
                "fixturechat".to_string(),
                "Fixture Colleague".to_string(),
            ],
            first_activity: Some(format!("2026-10-2{}T08:00:00.000Z", n % 10)),
            last_activity: Some(format!("2026-10-2{}T08:00:01.000Z", n % 10)),
            message_count: 2,
            url: None,
        },
        messages: vec![
            message(
                0,
                HistoryAuthorRole::SelfUser,
                &format!("page conversation {n} about kestrels"),
            ),
            message(1, HistoryAuthorRole::OtherHuman, "agreed, kestrels it is"),
        ],
    }
}

/// Cursor resume: a sync stopped after one page, by a page limit or by an
/// adapter failure, resumes after the last page written when the store is
/// opened again; the position is sealed at rest; a complete source is not
/// fetched again.
#[tokio::test]
async fn an_interrupted_sync_resumes_from_its_cursor() {
    let fixture = Fixture::new();
    let pages = vec![
        vec![adapter_conversation(1), adapter_conversation(2)],
        vec![adapter_conversation(3)],
        vec![adapter_conversation(4)],
    ];
    {
        let store = fixture.open().await;
        let adapter = PagedAdapter {
            pages: pages.clone(),
            asked: Mutex::new(Vec::new()),
            fail_at: Some(2),
        };
        let cursor = sync_adapter(&store, &adapter, 1).await.expect("first page");
        assert_eq!(cursor.position.as_deref(), Some("after-page-1"));
        assert_eq!(cursor.synced_conversations, 2);
        assert!(!cursor.complete);
        // The second run fails on the third page: the cursor stays after the
        // second.
        let error = sync_adapter(&store, &adapter, 10).await.expect_err("adapter failure");
        assert!(matches!(error, HistoryError::Adapter(_)), "{error}");
        assert_eq!(
            *adapter.asked.lock().expect("lock"),
            [
                None,
                Some("after-page-1".to_string()),
                Some("after-page-2".to_string())
            ]
        );
    }
    // The position is sealed: the raw row does not hold it.
    let raw = {
        let db = Database::open_sqlite_path(&fixture.path, &PoolConfig::default())
            .await
            .expect("open");
        let row = sqlx::query("SELECT encrypted_position FROM history_sync_cursors")
            .fetch_one(db.pool())
            .await
            .expect("cursor row");
        row.try_get::<Vec<u8>, _>("encrypted_position").expect("sealed position")
    };
    assert!(!raw.windows(b"after-page".len()).any(|w| w == b"after-page"));

    let store = fixture.open().await;
    let cursor = store
        .sync_cursor(
            LLM_CHAT_HISTORY_SOURCE,
            Some("fixturechat:fixture.user@example.invalid"),
        )
        .await
        .expect("read cursor")
        .expect("cursor");
    assert_eq!(cursor.position.as_deref(), Some("after-page-2"));
    assert_eq!(cursor.synced_conversations, 3);
    let adapter = PagedAdapter {
        pages,
        asked: Mutex::new(Vec::new()),
        fail_at: None,
    };
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    assert_eq!(cursor.synced_conversations, 4);
    assert_eq!(
        *adapter.asked.lock().expect("lock"),
        [Some("after-page-2".to_string())]
    );
    // Complete: another sync fetches nothing.
    let again = sync_adapter(&store, &adapter, 10).await.expect("complete");
    assert_eq!(again, cursor);
    assert_eq!(adapter.asked.lock().expect("lock").len(), 1);

    let all = store.conversations(&both(), 10).await.expect("list");
    assert_eq!(all.len(), 4, "each conversation once");
    // The model round-trips through the store: roles, reply parent,
    // reactions, edits, authors and attachments with extracted text.
    let stored = store
        .transcript("fixturechat-1", &both())
        .await
        .expect("read")
        .expect("present");
    assert_eq!(stored, adapter_conversation(1));
    assert_eq!(search(&store, "kestrels", &both()).await.len(), 4);
}

/// A page whose conversations belong elsewhere, or a source the store
/// cannot hold, is refused before anything is written.
#[tokio::test]
async fn a_foreign_page_is_refused() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    let error = store
        .write_sync_page(SyncPage {
            source: "not-a-history-source".to_string(),
            partition: None,
            account: None,
            conversations: Vec::new(),
            position: None,
            complete: true,
        })
        .await
        .expect_err("an unknown source");
    assert!(
        matches!(error, HistoryError::UnsupportedSource(_)),
        "{error}"
    );
    // SDS9: an adapter source's page must carry its provider account.
    let error = store
        .write_sync_page(SyncPage {
            source: "messages".to_string(),
            partition: None,
            account: None,
            conversations: Vec::new(),
            position: None,
            complete: true,
        })
        .await
        .expect_err("a messages page without its account");
    assert!(matches!(error, HistoryError::InvalidPage(_)), "{error}");
    let error = store
        .write_sync_page(SyncPage {
            source: LLM_CHAT_HISTORY_SOURCE.to_string(),
            partition: Some("fixturechat:another@example.invalid".to_string()),
            account: None,
            conversations: vec![adapter_conversation(1)],
            position: None,
            complete: true,
        })
        .await
        .expect_err("partition mismatch");
    assert!(matches!(error, HistoryError::InvalidPage(_)), "{error}");
    assert!(store.conversations(&both(), 10).await.expect("list").is_empty());

    // A backfill provider's chat must be keyed by its provider account id
    // (`specs/Chat-History-Sync-State.md` §4.4 invariant 1), which a page
    // does not carry: the store refuses it rather than guess, and the
    // cursor does not advance.
    let mut chatgpt = adapter_conversation(2);
    chatgpt.conversation.platform = "chatgpt".to_string();
    chatgpt.conversation.partition = Some(format!("chatgpt:{ACCOUNT}"));
    let error = store
        .write_sync_page(SyncPage {
            source: LLM_CHAT_HISTORY_SOURCE.to_string(),
            partition: Some(format!("chatgpt:{ACCOUNT}")),
            account: None,
            conversations: vec![chatgpt],
            position: Some("after-page-1".to_string()),
            complete: false,
        })
        .await
        .expect_err("a backfill provider's chat without its account key");
    assert!(matches!(error, HistoryError::Store(_)), "{error}");
    assert!(
        store
            .sync_cursor(LLM_CHAT_HISTORY_SOURCE, Some(&format!("chatgpt:{ACCOUNT}")))
            .await
            .expect("cursor")
            .is_none()
    );
    assert!(store.conversations(&both(), 10).await.expect("list").is_empty());
}

/// The schema change, against a fixture database written before it: a
/// store with sessions and no `history_sync_cursors` table gains the table on
/// open and keeps every session readable.
#[tokio::test]
async fn a_store_from_before_sds8_gains_the_cursor_table() {
    let fixture = Fixture::new();
    {
        let store = fixture.open().await;
        seed(&store).await;
    }
    {
        let db = Database::open_sqlite_path(&fixture.path, &PoolConfig::default())
            .await
            .expect("open");
        sqlx::query("DROP TABLE history_sync_cursors")
            .execute(db.pool())
            .await
            .expect("drop");
        let exists = sqlx::query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'history_sync_cursors'",
        )
        .fetch_optional(db.pool())
        .await
        .expect("query");
        assert!(exists.is_none(), "the fixture predates the table");
    }
    let store = fixture.open().await;
    assert_eq!(
        store.conversations(&both(), 10).await.expect("list").len(),
        3
    );
    assert!(
        store
            .sync_cursor(LLM_CHAT_HISTORY_SOURCE, None)
            .await
            .expect("cursor table exists")
            .is_none()
    );
}

/// A stored session maps onto the model: the summary's title, citations as
/// attachments, and a coding session as a `session-history` conversation without a partition
/// conversation.
#[tokio::test]
async fn stored_sessions_map_onto_the_model() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    let mut request = chat(
        "chat-cited",
        "gemini",
        ACCOUNT,
        "Cited answer",
        &[
            ("question", ChatRole::User),
            ("answer [1]", ChatRole::Assistant),
        ],
        "2026-10-24T08:00:00Z",
    );
    request.payload.turns[1].citations.push(crate::chat_history::ChatCitation {
        index: 1,
        url: Some("https://source.example.invalid/a".to_string()),
        title: Some("Source A".to_string()),
        cited_text: Some("the cited span".to_string()),
        kind: None,
    });
    store.inner().upsert_session(&request).await.expect("upsert");
    let transcript = store.transcript("chat-cited", &both()).await.expect("read").expect("present");
    assert_eq!(transcript.conversation.title, "Cited answer");
    assert_eq!(
        transcript.messages[1].attachments,
        [HistoryAttachment {
            name: "Source A".to_string(),
            media_type: Some("web".to_string()),
            url: Some("https://source.example.invalid/a".to_string()),
            extracted_text: Some("the cited span".to_string()),
        }]
    );
    seed(&store).await;
    let coding = store
        .transcript("coding-lantern", &both())
        .await
        .expect("read")
        .expect("present");
    assert_eq!(coding.conversation.source, SESSION_HISTORY_SOURCE);
    assert_eq!(coding.conversation.partition, None);
    assert_eq!(coding.conversation.platform, "claude-code");
    assert_eq!(coding.messages[0].message.platform_user_id, "self");
}

/// Masking covers every text field of the model, not only bodies and
/// titles: a secret an adapter puts in a reaction label, a reply parent, a
/// thread reference, a message or author id, an attachment's kind, the
/// partition or the platform's conversation id is filtered like a body, so
/// no field carries it past the masking. Every string the JSON of a
/// transcript holds gets the secret appended, except the conversation's id
/// (the handle a reader passes back, minted by the store), the fixed
/// vocabulary (source) and the times; after filtering the secret appears
/// nowhere else, and a thread still finds its (filtered) anchor.
#[test]
fn every_text_field_of_a_transcript_is_filtered() {
    struct MaskFixtureSecret;
    impl ContentFilter for MaskFixtureSecret {
        fn apply(&self, text: &str) -> (String, usize) {
            let count = text.matches(SECRET).count();
            (text.replace(SECRET, "[masked: secret]"), count)
        }
    }
    /// Keys whose values are not free text.
    const LEFT_AS_IS: &[&str] = &[
        "id",
        "source",
        "unit",
        "role",
        "platformTime",
        "editedAt",
        "firstActivity",
        "lastActivity",
    ];
    fn plant(value: &mut serde_json::Value, key: Option<&str>, planted: &mut usize) {
        match value {
            serde_json::Value::String(text) if !key.is_some_and(|k| LEFT_AS_IS.contains(&k)) => {
                text.push_str(&format!(" {SECRET}"));
                *planted += 1;
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    plant(item, key, planted);
                }
            }
            serde_json::Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    plant(item, Some(key.as_str()), planted);
                }
            }
            _ => {}
        }
    }

    let mut transcript = adapter_conversation(3);
    transcript.messages[1].message.thread_ref = Some("m0".to_string());
    transcript.messages[1].model = Some("fixture-model".to_string());
    transcript.messages[0].attachments[0].url = Some("https://files.example.invalid/n".into());
    transcript.conversation.url = Some("https://chat.example.invalid/c/3".to_string());
    let mut json = serde_json::to_value(&transcript).expect("serialize");
    let mut planted = 0usize;
    plant(&mut json, None, &mut planted);
    let planted_transcript: ConversationTranscript =
        serde_json::from_value(json).expect("deserialize the planted transcript");
    // The fields this test is about are filled and planted: it would not
    // notice an unfiltered field it never filled.
    let planted_in = |text: Option<&str>| text.is_some_and(|text| text.contains(SECRET));
    let (first, second) = (
        &planted_transcript.messages[0],
        &planted_transcript.messages[1],
    );
    for (field, value) in [
        (
            "reaction",
            second.reactions.first().map(|r| r.label.as_str()),
        ),
        ("reply parent", second.reply_to.as_deref()),
        ("thread", second.message.thread_ref.as_deref()),
        (
            "message id",
            Some(first.message.platform_message_id.as_str()),
        ),
        ("author id", Some(second.message.platform_user_id.as_str())),
        ("author", second.message.author_display.as_deref()),
        ("model", second.model.as_deref()),
        (
            "attachment kind",
            first.attachments.first().and_then(|a| a.media_type.as_deref()),
        ),
        (
            "attachment name",
            first.attachments.first().map(|a| a.name.as_str()),
        ),
        (
            "partition",
            planted_transcript.conversation.partition.as_deref(),
        ),
        (
            "platform id",
            planted_transcript.conversation.platform_conversation_id.as_deref(),
        ),
    ] {
        assert!(planted_in(value), "{field} was not planted: {value:?}");
    }

    let mut masked = 0usize;
    let filtered = filter_transcript(planted_transcript, &MaskFixtureSecret, &mut masked);
    assert_eq!(masked, planted, "every planted secret is counted");
    let text = serde_json::to_string(&filtered).expect("serialize");
    assert!(!text.contains(SECRET), "a field kept the secret: {text}");

    // Ids are filtered alike wherever they occur, so a thread anchored on a
    // filtered id finds it and its reply.
    let anchor = filtered.messages[0].id().to_string();
    assert!(anchor.contains("[masked: secret]"), "{anchor}");
    let thread = HistoryThread::around(filtered, &anchor, ThreadBounds::clamped(Some(0), Some(0)))
        .expect("the filtered anchor is found");
    assert_eq!(thread.messages.len(), 2, "the anchor and its reply");

    // A conversation summary is filtered the same way.
    let mut conversation = adapter_conversation(4).conversation;
    let mut json = serde_json::to_value(&conversation).expect("serialize");
    plant(&mut json, None, &mut 0);
    conversation = serde_json::from_value(json).expect("deserialize");
    let mut masked = 0usize;
    filter_conversation(&mut conversation, &MaskFixtureSecret, &mut masked);
    let text = serde_json::to_string(&conversation).expect("serialize");
    assert!(
        !text.contains(SECRET),
        "a conversation field kept the secret: {text}"
    );
    assert!(masked >= 5, "{masked}");
}

/// The caps on how many conversations one read decrypts count only the
/// sources the reader may read. With a cap of one and a newer
/// `session-history` conversation that also matches, a reader of
/// `llm-chat-history` still finds its chat, and lists it: another source's
/// conversations neither crowd its own out nor reveal, through which of its
/// own the cap cuts off, how much of that source matches. A reader of both
/// sources is still held to the cap.
#[tokio::test]
async fn the_decrypt_caps_count_only_the_readable_sources() {
    let fixture = Fixture::new();
    let store = fixture.open().await.with_caps(1, 1);
    seed(&store).await;
    store
        .inner()
        .index_coding_session(&CodingSessionIndexInput {
            session_id: "coding-heron".to_string(),
            task_id: Some("task-heron".to_string()),
            agent_name: "claude-code".to_string(),
            model: None,
            title: "Heron detector".to_string(),
            working_dir: Some("/workspace/fixture".to_string()),
            ahr_path: None,
            created_at: "2026-10-25T08:00:00Z".to_string(),
            updated_at: "2026-10-25T09:00:00Z".to_string(),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: "train the slate heron detector".to_string(),
                created_at: Some("2026-10-25T08:00:00Z".to_string()),
                model: None,
                citations: Vec::new(),
            }],
        })
        .await
        .expect("seed the newer coding session");

    let chats = HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE]);
    assert_eq!(search(&store, "heron", &chats).await, ["chat-heron"]);
    let listed: Vec<String> = store
        .conversations(&chats, 10)
        .await
        .expect("list")
        .into_iter()
        .map(|conversation| conversation.id)
        .collect();
    assert_eq!(listed, ["chat-heron"]);
    // Both sources: the cap admits only the newest candidate.
    assert_eq!(search(&store, "heron", &both()).await, ["coding-heron"]);
}

// ===========================================================================
// SDS9: the adapter sources (`messages`, `email`, `forums`)
// ===========================================================================

const SLACK_ACCOUNT_ID: &str = "T0FIXTURE.U0FIXTURE";
/// A word only the adapter conversation holds.
const ADAPTER_WORD: &str = "quetzalcoatlus";

fn slack_account() -> SyncAccount {
    SyncAccount {
        platform: "slack".to_string(),
        account_id: SLACK_ACCOUNT_ID.to_string(),
        label: Some("Fixture Workspace".to_string()),
    }
}

/// A Slack channel day of `account`, as the adapter builds it.
fn channel_day(
    account: &SyncAccount,
    day: &str,
    messages: &[(&str, &str)],
) -> ConversationTranscript {
    let partition = account.partition();
    ConversationTranscript {
        conversation: Conversation {
            id: format!("slack:C0GEN/{day}"),
            source: ah_domain_types::conversation::MESSAGES_SOURCE.to_string(),
            partition: Some(partition),
            platform: "slack".to_string(),
            platform_conversation_id: Some(format!("C0GEN/{day}")),
            unit: ConversationUnit::SlidingWindow,
            title: format!("#general · {day}"),
            participants: vec!["Fixture Ada".to_string()],
            first_activity: Some(format!("{day}T08:00:00.000Z")),
            last_activity: Some(format!("{day}T09:00:00.000Z")),
            message_count: messages.len() as u32,
            url: None,
        },
        messages: messages
            .iter()
            .enumerate()
            .map(|(i, (id, body))| HistoryMessage {
                message: InboundMessage {
                    channel_type: "slack".to_string(),
                    platform_message_id: (*id).to_string(),
                    platform_chat_id: "C0GEN".to_string(),
                    platform_user_id: "U0ADA".to_string(),
                    author_display: Some("Fixture Ada".to_string()),
                    body: (*body).to_string(),
                    timestamp: 1_792_483_200 + i as i64,
                    thread_ref: None,
                },
                role: HistoryAuthorRole::OtherHuman,
                platform_time: None,
                edited_at: None,
                reply_to: None,
                reactions: Vec::new(),
                attachments: vec![HistoryAttachment {
                    name: "notes.txt".to_string(),
                    media_type: Some("text/plain".to_string()),
                    url: None,
                    extracted_text: Some(format!("attachment of {id}")),
                }],
                model: None,
            })
            .collect(),
    }
}

fn adapter_page(
    account: Option<SyncAccount>,
    conversations: Vec<ConversationTranscript>,
) -> SyncPage {
    SyncPage {
        source: ah_domain_types::conversation::MESSAGES_SOURCE.to_string(),
        partition: Some(slack_account().partition()),
        account,
        conversations,
        position: Some("p1".to_string()),
        complete: false,
    }
}

/// SDS9: an adapter source's conversation is stored apart from the chat
/// sessions, under an opaque id the store mints, and nothing of it reaches
/// the database file in the clear: not the account id, not the partition,
/// not a word of its content or attachments. The legacy chat-history
/// listing never serves it; the history model does, merged when written
/// again (a later page of the same day adds its message).
#[tokio::test]
async fn adapter_conversations_are_sealed_apart_and_merge() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    seed(&store).await;
    let account = slack_account();
    store
        .write_sync_page(adapter_page(
            Some(account.clone()),
            vec![channel_day(
                &account,
                "2026-10-20",
                &[("1.0", &format!("the {ADAPTER_WORD} flies"))],
            )],
        ))
        .await
        .expect("write");
    store
        .write_sync_page(adapter_page(
            Some(account.clone()),
            vec![channel_day(
                &account,
                "2026-10-20",
                &[("2.0", "a later message")],
            )],
        ))
        .await
        .expect("write again");
    let messages = HistoryFilter::of_sources(&[ah_domain_types::conversation::MESSAGES_SOURCE]);
    let listed = store.conversations(&messages, 10).await.expect("list");
    assert_eq!(listed.len(), 1, "one channel day");
    let id = listed[0].id.clone();
    assert!(
        id.starts_with("msg-") && !id.contains(SLACK_ACCOUNT_ID),
        "{id}"
    );
    let transcript = store.transcript(&id, &messages).await.expect("read").expect("present");
    assert_eq!(
        transcript.messages.len(),
        2,
        "the second page merged into the day"
    );
    assert_eq!(
        transcript.conversation.partition.as_deref(),
        Some("slack:T0FIXTURE.U0FIXTURE")
    );
    assert!(store.transcript(&id, &both_but_messages()).await.expect("read").is_none());

    let legacy = store
        .inner()
        .list_sessions(
            crate::SessionKindFilter::All,
            crate::ChatOriginFilter::All,
            None,
            100,
        )
        .await
        .expect("legacy listing");
    assert!(
        legacy.iter().all(|session| session.session_id != id),
        "the chat-history tree never sees an adapter conversation"
    );
    assert_eq!(legacy.len(), 3, "only the seeded sessions");

    drop(store);
    // The database file and its write-ahead log (which holds every page
    // written since the last checkpoint).
    let mut bytes = std::fs::read(&fixture.path).expect("read the database file");
    let wal = fixture.path.with_file_name("daemon.sqlite-wal");
    if let Ok(log) = std::fs::read(&wal) {
        bytes.extend(log);
    }
    // Vacuity guard: a chat session's plaintext classification column (its
    // account) is visible in these bytes, so the rows' pages were read.
    assert!(
        bytes.windows(ACCOUNT.len()).any(|w| w == ACCOUNT.as_bytes()),
        "the bytes read do not hold the rows' pages"
    );
    for needle in [
        SLACK_ACCOUNT_ID,
        "slack:T0FIXTURE",
        ADAPTER_WORD,
        "attachment of 1.0",
        "C0GEN",
    ] {
        assert!(
            !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
            "{needle:?} reached the database file in the clear"
        );
    }
}

fn both_but_messages() -> HistoryFilter {
    HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE])
}

/// SDS9: a page of an adapter source must carry its provider account, be
/// written to that account's partition, and hold only that platform's
/// conversations; a session-history page carries no account.
#[tokio::test]
async fn an_adapter_page_belongs_to_its_account() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    let account = slack_account();
    let day = channel_day(&account, "2026-10-20", &[("1.0", "x")]);
    let other = SyncAccount {
        account_id: "T0OTHER.U0OTHER".to_string(),
        ..slack_account()
    };
    let mut gmail_like = day.clone();
    gmail_like.conversation.platform = "gmail".to_string();
    let mut session_page = adapter_page(Some(account.clone()), Vec::new());
    session_page.source = SESSION_HISTORY_SOURCE.to_string();
    session_page.partition = None;
    for page in [
        adapter_page(None, vec![day.clone()]),
        adapter_page(Some(other), vec![day.clone()]),
        adapter_page(Some(account.clone()), vec![gmail_like]),
        session_page,
    ] {
        let error = store.write_sync_page(page).await.expect_err("refused");
        assert!(matches!(error, HistoryError::InvalidPage(_)), "{error}");
    }
    let mut no_platform_id = day;
    no_platform_id.conversation.platform_conversation_id = None;
    let error = store
        .write_sync_page(adapter_page(Some(account), vec![no_platform_id]))
        .await
        .expect_err("no platform id");
    assert!(
        error.to_string().contains("platform's conversation id"),
        "{error}"
    );
    assert!(store.conversations(&both(), 10).await.expect("list").is_empty());
}

/// SDS9: one partition per account. Two accounts' conversations of the same
/// channel are two conversations; the partition filter (matched by keyed
/// tag) and the sources listing name each account; one search spans the
/// adapter source and the chat sources, attachment text included, and a
/// reader of one source finds nothing of another.
#[tokio::test]
async fn partitions_filters_and_one_search_across_sources() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    seed(&store).await;
    let first = slack_account();
    let second = SyncAccount {
        account_id: "T0SECOND.U0FIXTURE".to_string(),
        ..slack_account()
    };
    for account in [&first, &second] {
        let mut page = adapter_page(
            Some(account.clone()),
            vec![channel_day(
                account,
                "2026-10-20",
                &[("1.0", "copper heron in slack")],
            )],
        );
        page.partition = Some(account.partition());
        store.write_sync_page(page).await.expect("write");
    }
    let all = store.conversations(&both(), 50).await.expect("list");
    assert_eq!(all.len(), 5, "three seeded sessions and two channel days");
    let narrowed = HistoryFilter {
        partition: Some(second.partition()),
        ..both()
    };
    let second_only = store.conversations(&narrowed, 50).await.expect("list");
    assert_eq!(second_only.len(), 1);
    assert_eq!(
        second_only[0].partition.as_deref(),
        Some("slack:T0SECOND.U0FIXTURE")
    );

    let sources = store.sources(&both()).await.expect("sources");
    let messages = sources
        .sources
        .iter()
        .find(|s| s.source == ah_domain_types::conversation::MESSAGES_SOURCE)
        .expect("messages listed");
    assert_eq!(messages.conversations, 2);
    let names: Vec<&str> = messages.partitions.iter().map(|p| p.partition.as_str()).collect();
    assert_eq!(
        names,
        ["slack:T0FIXTURE.U0FIXTURE", "slack:T0SECOND.U0FIXTURE"]
    );

    let hits = search(&store, "heron", &both()).await;
    assert!(hits.iter().any(|id| id.starts_with("msg-")), "{hits:?}");
    assert!(hits.iter().any(|id| !id.starts_with("msg-")), "{hits:?}");
    let attachment = search(&store, "\"attachment of\"", &both()).await;
    assert_eq!(attachment.len(), 2, "attachment text is searched");
    let chats_only = search(&store, "heron", &both_but_messages()).await;
    assert!(
        chats_only.iter().all(|id| !id.starts_with("msg-")),
        "{chats_only:?}"
    );
    let messages_only =
        HistoryFilter::of_sources(&[ah_domain_types::conversation::MESSAGES_SOURCE]);
    assert!(
        search(&store, "heron", &messages_only)
            .await
            .iter()
            .all(|id| id.starts_with("msg-"))
    );
}

/// SDS9 (HBR8): an `llm-chat-history` page that carries its provider
/// account writes the chat keyed `id:<account id>`, partitioned by the
/// account's label; the same page without the account is still refused for
/// a backfill provider, and a mismatched partition is refused.
#[tokio::test]
async fn an_llm_chat_page_with_its_account_is_keyed() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    let account = SyncAccount {
        platform: "chatgpt".to_string(),
        account_id: "user-0123456789abcdef01234567".to_string(),
        label: Some(ACCOUNT.to_string()),
    };
    let mut chat = adapter_conversation(1);
    chat.conversation.id = format!("chatgpt:{ACCOUNT}:c-keyed");
    chat.conversation.platform = "chatgpt".to_string();
    chat.conversation.partition = Some(format!("chatgpt:{ACCOUNT}"));
    let page = |account: Option<SyncAccount>, partition: &str| SyncPage {
        source: LLM_CHAT_HISTORY_SOURCE.to_string(),
        partition: Some(partition.to_string()),
        account,
        conversations: vec![{
            let mut c = chat.clone();
            c.conversation.partition = Some(partition.to_string());
            c
        }],
        position: Some("p1".to_string()),
        complete: true,
    };
    let wrong = store
        .write_sync_page(page(
            Some(account.clone()),
            "chatgpt:someone-else@example.invalid",
        ))
        .await
        .expect_err("wrong partition");
    assert!(matches!(wrong, HistoryError::InvalidPage(_)), "{wrong}");
    store
        .write_sync_page(page(Some(account), &format!("chatgpt:{ACCOUNT}")))
        .await
        .expect("a keyed chat page");
    let stored = store
        .inner()
        .get_session(&format!("chatgpt:{ACCOUNT}:c-keyed"))
        .await
        .expect("read")
        .expect("stored");
    assert_eq!(
        stored.account_key.as_deref(),
        Some("id:user-0123456789abcdef01234567")
    );
    let transcript = store
        .transcript(&format!("chatgpt:{ACCOUNT}:c-keyed"), &both())
        .await
        .expect("read")
        .expect("served");
    assert_eq!(
        transcript.conversation.partition.as_deref(),
        Some(&*format!("chatgpt:{ACCOUNT}"))
    );
}

/// SDS9: a complete cursor reopened keeps its position, so the next sync
/// continues incrementally from where the last pass ended.
#[tokio::test]
async fn a_reopened_cursor_keeps_its_position() {
    let fixture = Fixture::new();
    let store = fixture.open().await;
    let account = slack_account();
    let mut page = adapter_page(Some(account.clone()), Vec::new());
    page.complete = true;
    page.position = Some("{\"oldest\":\"9.0\"}".to_string());
    store.write_sync_page(page).await.expect("write");
    let partition = account.partition();
    store
        .reopen_sync_cursor(
            ah_domain_types::conversation::MESSAGES_SOURCE,
            Some(&partition),
        )
        .await
        .expect("reopen");
    let cursor = store
        .sync_cursor(
            ah_domain_types::conversation::MESSAGES_SOURCE,
            Some(&partition),
        )
        .await
        .expect("cursor")
        .expect("present");
    assert!(!cursor.complete);
    assert_eq!(cursor.position.as_deref(), Some("{\"oldest\":\"9.0\"}"));
}
