// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 cutover step 2: the chat-session seam (`ChatSessionStore`) over the
//! page-encrypted `history.sqlite` (`Fts5HistoryStore`), against the SDS8
//! row-encrypted `chat_sessions` of `daemon.sqlite`
//! (`EncryptedChatHistoryStore`), which serves every caller today.
//!
//! Every case drives both stores through the seam with the same writes and
//! compares what every read returns: sessions, listings under each filter,
//! search hits and scores, source captures, storage totals, the errors of
//! refused writes, the sync state a keyed write leaves, and the
//! conversation-model reads of Agent Harbor's own sources
//! (`specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of
//! the history database (SDS2, SDS3)", "The chat-session records"). The
//! migration case checks that `migrate_history` carries every record, so the
//! migrated `history.sqlite` reads as the pre-migration backup does.
//!
//! No mocks: every store is opened over real SQLite files in temporary
//! directories, `history.sqlite` keyed with SQLCipher. Every identity, body
//! and account is an invented fixture (`fixture.*@example.invalid`); no test
//! touches a real user database, the real keyring or the real HOME.

use std::collections::BTreeMap;

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatCitation, ChatConversationPayload, ChatHistoryError, ChatOrigin,
    ChatOriginFilter, ChatRole, ChatSearchQuery, ChatSessionAccount, ChatSourceCapture,
    ChatSurface, ChatTurn, CodingSessionIndexInput, EncryptedChatHistoryStore, HistoryScope,
    SessionKindFilter, UpsertChatSessionRequest,
};
use ah_local_db::history::conversation::{LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE};
use ah_local_db::history::migration::migrate_history;
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{
    ChatSessionStore, EncryptedHistoryStore, Fts5HistoryStore, HistoryFilter, HistoryStore,
    Unfiltered, history_database_key,
};
use ah_local_db::{Database, PoolConfig};
use ah_vault_crypto::SymmetricKey;
use sqlx::Row as _;

const MASTER_KEY: [u8; 32] = [0x6A; 32];

/// The two stores under test, each with its own sync state.
struct Stores {
    _dir: tempfile::TempDir,
    _legacy_db: Database,
    _state_db: Database,
    legacy: EncryptedChatHistoryStore,
    sds3: Fts5HistoryStore,
}

impl Stores {
    fn both(&self) -> [&dyn ChatSessionStore; 2] {
        [&self.legacy, &self.sds3]
    }

    /// Each store's sync-state pool: the SDS8 store's own `daemon.sqlite`,
    /// and the one attached to `history.sqlite`.
    fn state_pools(&self) -> [&sqlx::AnyPool; 2] {
        [self._legacy_db.pool(), self._state_db.pool()]
    }
}

async fn open_stores() -> Stores {
    let dir = tempfile::tempdir().expect("tempdir");
    let legacy_db =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open the SDS8 daemon.sqlite");
    let legacy = EncryptedChatHistoryStore::open_with_master_key(
        legacy_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the SDS8 store");
    // The SDS3 store's sync state: a second daemon.sqlite with the chat
    // history schema, holding nothing but sync state.
    let state_db = Database::open_sqlite_path(
        &dir.path().join("state/daemon.sqlite"),
        &PoolConfig::default(),
    )
    .await
    .expect("open the sync-state daemon.sqlite");
    EncryptedChatHistoryStore::ensure_schema(state_db.pool())
        .await
        .expect("sync-state schema");
    let sds3 = Fts5HistoryStore::open(
        &dir.path().join("state/history.sqlite"),
        history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite")
    .with_sync_state(state_db.pool().clone())
    .await
    .expect("attach the sync state");
    Stores {
        _dir: dir,
        _legacy_db: legacy_db,
        _state_db: state_db,
        legacy,
        sds3,
    }
}

fn turn(index: u32, role: ChatRole, content: &str, model: Option<&str>) -> ChatTurn {
    ChatTurn {
        turn_index: index,
        role,
        content: content.to_string(),
        created_at: Some(format!("2026-11-0{}T10:0{index}:00+00:00", index % 9 + 1)),
        model: model.map(str::to_string),
        citations: Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn request(
    session_id: &str,
    provider: &str,
    profile: &str,
    conversation: Option<&str>,
    origin: ChatOrigin,
    account: Option<(&str, Option<&str>)>,
    title: &str,
    turns: Vec<ChatTurn>,
    day: u32,
) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    if let Some((_, Some(label))) = account {
        extra_metadata.insert("account_email".to_string(), label.to_string());
    }
    UpsertChatSessionRequest {
        session_id: session_id.to_string(),
        provider: provider.to_string(),
        profile_name: profile.to_string(),
        provider_conversation_id: conversation.map(str::to_string),
        origin,
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: format!("2026-10-{day:02}T08:00:00Z"),
        updated_at: format!("2026-10-{day:02}T09:30:00.250+00:00"),
        payload: ChatConversationPayload {
            title: title.to_string(),
            provider_url: conversation.map(|c| format!("https://example.invalid/c/{c}")),
            model: Some("fixture-model".to_string()),
            turns,
            extra_metadata,
        },
        source: None,
        account: account.map(|(key, label)| ChatSessionAccount {
            account_key: key.to_string(),
            label: label.map(str::to_string),
        }),
    }
}

fn backfill() -> ChatOrigin {
    ChatOrigin::Human {
        surface: ChatSurface::Backfill,
    }
}

fn agent_ask(path: &str) -> ChatOrigin {
    ChatOrigin::AgentAsk {
        in_agent_shell: true,
        incognito: true,
        ahr_session_id: Some("fixture-ahr-session".to_string()),
        ahr_path: Some(path.to_string()),
    }
}

/// The writes of the shared corpus, in order: backfilled chats of two
/// accounts with a source capture and citations, a rewrite from another
/// profile (matched by account, not profile), a Gemini id in both spellings,
/// `ah ask` consultations a later backfill must not reclassify, a WebUI chat
/// and a CLI chat without an account, and a coding session.
fn corpus() -> Vec<UpsertChatSessionRequest> {
    let mut with_source = request(
        "chat-gpt-1",
        "chatgpt",
        "default",
        Some("c-0001"),
        backfill(),
        Some((
            "id:user-FixtureAdaAccount0000001",
            Some("fixture.ada@example.invalid"),
        )),
        "Rust lifetimes explained",
        vec![
            turn(
                0,
                ChatRole::User,
                "How do lifetimes work in Rust borrowck?",
                None,
            ),
            {
                let mut answer = turn(
                    1,
                    ChatRole::Assistant,
                    "Lifetimes describe how long references stay valid [1].",
                    Some("gpt-fixture"),
                );
                answer.citations.push(ChatCitation {
                    index: 1,
                    url: Some("https://example.invalid/lifetimes".to_string()),
                    title: Some("The fixture book".to_string()),
                    cited_text: Some("references stay valid".to_string()),
                    kind: None,
                });
                answer
            },
        ],
        3,
    );
    with_source.source = Some(ChatSourceCapture {
        provider: "chatgpt".to_string(),
        schema: "chatgpt.backend-api.conversation/v1".to_string(),
        captured_at: "2026-10-03T09:31:00Z".to_string(),
        body: r#"{"mapping":{"fixture":true}}"#.to_string(),
    });
    let mut rewrite = request(
        "chat-gpt-1-other-profile",
        "chatgpt",
        "Profile 2",
        Some("c-0001"),
        backfill(),
        Some(("id:user-FixtureAdaAccount0000001", None)),
        "Rust lifetimes explained again",
        vec![
            turn(
                0,
                ChatRole::User,
                "How do lifetimes work in Rust borrowck?",
                None,
            ),
            turn(
                1,
                ChatRole::Assistant,
                "They bound reference validity; see NLL.",
                Some("gpt-fixture"),
            ),
        ],
        4,
    );
    rewrite.payload.extra_metadata.insert("tags".to_string(), "fixture".to_string());
    vec![
        with_source,
        request(
            "chat-claude-1",
            "claude",
            "work",
            Some("claude-conv-7"),
            backfill(),
            Some((
                "id:0f1e2d3c-4b5a-4968-8776-655443322110",
                Some("fixture.bob@example.invalid"),
            )),
            "Kubernetes ingress debugging",
            vec![
                turn(0, ChatRole::User, "My ingress returns 502 from nginx", None),
                turn(
                    1,
                    ChatRole::Assistant,
                    "Check the upstream service port mapping.",
                    None,
                ),
            ],
            5,
        ),
        rewrite,
        request(
            "chat-gemini-1",
            "gemini",
            "default",
            Some("c_gem123"),
            backfill(),
            Some((
                "id:12345678901234567890",
                Some("fixture.ada@example.invalid"),
            )),
            "Sourdough hydration",
            vec![turn(
                0,
                ChatRole::User,
                "What hydration for sourdough bread?",
                None,
            )],
            6,
        ),
        request(
            "chat-gemini-1-bare",
            "gemini",
            "default",
            Some("gem123"),
            backfill(),
            Some((
                "id:12345678901234567890",
                Some("fixture.ada@example.invalid"),
            )),
            "Sourdough hydration and levain",
            vec![
                turn(
                    0,
                    ChatRole::User,
                    "What hydration for sourdough bread?",
                    None,
                ),
                turn(
                    1,
                    ChatRole::Assistant,
                    "Around 75 percent with a stiff levain.",
                    None,
                ),
            ],
            7,
        ),
        request(
            "ask-local-1",
            "local",
            "default",
            Some("ask-1"),
            agent_ask("/fixture/ask.ahr"),
            None,
            "Agent consultation about parsers",
            vec![turn(
                0,
                ChatRole::User,
                "Which parser combinator crate fits?",
                None,
            )],
            8,
        ),
        request(
            "ask-local-1-backfilled",
            "local",
            "default",
            Some("ask-1"),
            backfill(),
            None,
            "Agent consultation about parsers (backfilled)",
            vec![
                turn(
                    0,
                    ChatRole::User,
                    "Which parser combinator crate fits?",
                    None,
                ),
                turn(
                    1,
                    ChatRole::Assistant,
                    "nom or winnow are common choices.",
                    None,
                ),
            ],
            9,
        ),
        request(
            "ask-grok-1",
            "grok",
            "default",
            Some("grok-conv-1"),
            agent_ask("/fixture/grok.ahr"),
            Some(("id:a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d", None)),
            "Grok consultation on tokio",
            vec![turn(
                0,
                ChatRole::User,
                "Is tokio::select! cancellation safe?",
                None,
            )],
            10,
        ),
        request(
            "ask-grok-1-backfill",
            "grok",
            "default",
            Some("grok-conv-1"),
            backfill(),
            Some((
                "id:a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
                Some("fixture.ada@example.invalid"),
            )),
            "Grok consultation on tokio",
            vec![
                turn(
                    0,
                    ChatRole::User,
                    "Is tokio::select! cancellation safe?",
                    None,
                ),
                turn(
                    1,
                    ChatRole::Assistant,
                    "Only for cancellation-safe futures.",
                    None,
                ),
            ],
            11,
        ),
        request(
            "webui-1",
            "local",
            "default",
            None,
            ChatOrigin::Human {
                surface: ChatSurface::Webui,
            },
            None,
            "Weekend hiking plan",
            vec![turn(
                0,
                ChatRole::User,
                "Plan a hike near the fixture lake",
                None,
            )],
            12,
        ),
        request(
            "cli-1",
            "local",
            "laptop",
            Some("cli-conv"),
            ChatOrigin::Human {
                surface: ChatSurface::Cli,
            },
            None,
            "Shell scripting help",
            vec![turn(
                0,
                ChatRole::User,
                "Quote variables in bash scripts? sk-notakey",
                None,
            )],
            13,
        ),
    ]
}

fn coding() -> CodingSessionIndexInput {
    CodingSessionIndexInput {
        session_id: "coding-1".to_string(),
        task_id: Some("task-fixture-1".to_string()),
        agent_name: "claude-code".to_string(),
        model: Some("fixture-coder".to_string()),
        title: "Fix the flaky lifetimes test".to_string(),
        working_dir: Some("/fixture/repo".to_string()),
        ahr_path: Some("/fixture/coding.ahr".to_string()),
        created_at: "2026-10-14T08:00:00Z".to_string(),
        updated_at: "2026-10-14T11:00:00Z".to_string(),
        turns: vec![
            turn(
                0,
                ChatRole::User,
                "Fix the flaky lifetimes test in borrowck",
                None,
            ),
            turn(
                1,
                ChatRole::Tool,
                "cargo test -p fixture -- lifetimes",
                None,
            ),
        ],
    }
}

/// Write the corpus to both stores; every write must store the same id.
async fn populate(stores: &Stores) -> Vec<String> {
    let mut ids = Vec::new();
    for req in corpus() {
        let [a, b] = stores.both();
        let left = a.upsert_session(&req).await.expect("SDS8 write");
        let right = b.upsert_session(&req).await.expect("SDS3 write");
        assert_eq!(
            left, right,
            "both stores keep {} under the same id",
            req.session_id
        );
        ids.push(left);
    }
    let [a, b] = stores.both();
    let left = a.index_coding_session(&coding()).await.expect("SDS8 coding index");
    let right = b.index_coding_session(&coding()).await.expect("SDS3 coding index");
    assert_eq!(left, right);
    ids.push(left);
    ids
}

/// Every read of the seam answers the same from `left` and `right`.
async fn assert_same_reads(
    left: &dyn ChatSessionStore,
    right: &dyn ChatSessionStore,
    ids: &[String],
) {
    let mut probe_ids: Vec<String> = ids.to_vec();
    probe_ids.extend(["c-0001", "unknown-session", ""].map(str::to_string));
    for id in &probe_ids {
        assert_eq!(
            left.get_session(id).await.expect("get"),
            right.get_session(id).await.expect("get"),
            "get_session({id:?})"
        );
        assert_eq!(
            left.has_session_source(id).await.expect("has source"),
            right.has_session_source(id).await.expect("has source"),
            "has_session_source({id:?})"
        );
        assert_eq!(
            left.get_session_source(id).await.expect("source"),
            right.get_session_source(id).await.expect("source"),
            "get_session_source({id:?})"
        );
    }
    let kinds = [
        SessionKindFilter::All,
        SessionKindFilter::Chat,
        SessionKindFilter::Coding,
    ];
    let origins = [
        ChatOriginFilter::All,
        ChatOriginFilter::HumanOnly,
        ChatOriginFilter::AgentAskOnly,
    ];
    let providers = [
        None,
        Some(""),
        Some("chatgpt"),
        Some("local"),
        Some("claude-code"),
        Some("none"),
    ];
    let profiles = [
        None,
        Some(""),
        Some("default"),
        Some("Profile 2"),
        Some("fixture.ada@example.invalid"),
        Some("coding"),
    ];
    for kind in kinds {
        for origin in origins {
            for provider in providers {
                for profile in profiles {
                    for limit in [1usize, 3, 50] {
                        assert_eq!(
                            left.list_sessions_filtered(kind, origin, provider, profile, limit)
                                .await
                                .expect("list"),
                            right
                                .list_sessions_filtered(kind, origin, provider, profile, limit)
                                .await
                                .expect("list"),
                            "list {kind:?} {origin:?} {provider:?} {profile:?} {limit}"
                        );
                    }
                }
            }
        }
    }
    let queries = [
        "lifetimes",
        "rust borrowck",
        "life",
        "ingress 502",
        "sourdough",
        "parser",
        "tokio",
        "cancellation-safe",
        "the",
        "sk-notakey",
        "xyzzy",
        "   ",
        "\"references stay\"",
        "75",
    ];
    for query in queries {
        for kind in kinds {
            for origin in origins {
                for (provider, profile) in [
                    (None, None),
                    (Some("chatgpt"), None),
                    (None, Some("fixture.ada@example.invalid")),
                    (None, Some("default")),
                ] {
                    let search = ChatSearchQuery {
                        query: query.to_string(),
                        origin_filter: origin,
                        provider: provider.map(str::to_string),
                        profile_name: profile.map(str::to_string),
                        limit: 5,
                    };
                    assert_eq!(
                        left.search_unified(&search, kind).await.expect("search"),
                        right.search_unified(&search, kind).await.expect("search"),
                        "search {query:?} {kind:?} {origin:?} {provider:?} {profile:?}"
                    );
                }
            }
        }
        let all = ChatSearchQuery {
            query: query.to_string(),
            origin_filter: ChatOriginFilter::All,
            ..ChatSearchQuery::default()
        };
        assert_eq!(
            left.search(&all).await.expect("search"),
            right.search(&all).await.expect("search")
        );
    }
    assert_eq!(
        left.storage_totals().await.expect("totals"),
        right.storage_totals().await.expect("totals"),
        "storage_totals"
    );
}

/// The required case: the corpus written to both stores reads the same
/// through every method of the seam.
#[tokio::test]
async fn every_read_of_the_chat_session_seam_matches_the_sds8_store() {
    let stores = open_stores().await;
    let ids = populate(&stores).await;
    let [left, right] = stores.both();
    // The corpus exercises what it claims to: the profile-independent match,
    // the Gemini spellings, and the AgentAsk origin a backfill keeps.
    assert_eq!(
        ids[2], "chat-gpt-1",
        "a rewrite from another profile matches by account"
    );
    assert_eq!(
        ids[4], "chat-gemini-1",
        "a bare Gemini id matches its c_ spelling"
    );
    assert_eq!(ids[6], "ask-local-1");
    let kept = right.get_session("ask-grok-1").await.expect("get").expect("stored");
    assert!(
        matches!(kept.origin, ChatOrigin::AgentAsk { .. }),
        "a backfill keeps AgentAsk"
    );
    let gpt = right.get_session("chat-gpt-1").await.expect("get").expect("stored");
    assert_eq!(gpt.account_email(), Some("fixture.ada@example.invalid"));
    assert!(
        right.has_session_source("chat-gpt-1").await.expect("source"),
        "the capture is kept"
    );
    assert_same_reads(left, right, &ids).await;
    assert_eq!(
        left.scope(),
        right.scope(),
        "both name tenant zero's one member"
    );
}

/// Both stores refuse the same writes with the same errors, and write
/// nothing for them.
#[tokio::test]
async fn both_stores_refuse_the_same_writes() {
    let stores = open_stores().await;
    populate(&stores).await;
    let human = || ChatOrigin::Human {
        surface: ChatSurface::Webui,
    };
    let body = || vec![turn(0, ChatRole::User, "refused fixture body", None)];
    let refused = [
        // A backfill provider's chat without its account.
        request(
            "r-1",
            "chatgpt",
            "default",
            Some("c-r1"),
            backfill(),
            None,
            "r1",
            body(),
            15,
        ),
        // An account key that is not one of the provider's.
        request(
            "r-2",
            "claude",
            "default",
            Some("c-r2"),
            backfill(),
            Some(("email:fixture@example.invalid", None)),
            "r2",
            body(),
            15,
        ),
        // An account on a session that carries none.
        request(
            "r-3",
            "local",
            "default",
            None,
            human(),
            Some(("id:x", None)),
            "r3",
            body(),
            15,
        ),
        // Another account's session id: never overwritten.
        request(
            "chat-gpt-1",
            "chatgpt",
            "default",
            Some("c-other"),
            backfill(),
            Some(("id:user-FixtureOtherAccount00002", None)),
            "r4",
            body(),
            15,
        ),
    ];
    for req in &refused {
        let [a, b] = stores.both();
        let left = a.upsert_session(req).await.expect_err("SDS8 refuses");
        let right = b.upsert_session(req).await.expect_err("SDS3 refuses");
        assert!(
            matches!(left, ChatHistoryError::InvalidArgument(_)),
            "{left}"
        );
        assert_eq!(
            left.to_string(),
            right.to_string(),
            "the same refusal for {}",
            req.session_id
        );
    }
    let [left, right] = stores.both();
    for id in ["r-1", "r-2", "r-3"] {
        assert!(
            right.get_session(id).await.expect("get").is_none(),
            "{id} was not written"
        );
    }
    let other = left.get_session("chat-gpt-1").await.expect("get").expect("kept");
    assert_eq!(
        other.summary.title, "Rust lifetimes explained again",
        "the stored session is kept"
    );
    assert_same_reads(left, right, &["chat-gpt-1".to_string()]).await;
    // No account row for the refused accounts in either sync state.
    for pool in stores.state_pools() {
        let n: i64 = sqlx::query("SELECT COUNT(*) AS n FROM chat_accounts WHERE account_key = ?")
            .bind("id:user-FixtureOtherAccount00002")
            .fetch_one(pool)
            .await
            .expect("count")
            .try_get("n")
            .expect("n");
        assert_eq!(n, 0);
    }
}

/// A keyed write leaves the same account rows and sync rows in both sync
/// states, and a merged-away id resolves alike for a read and a write.
#[tokio::test]
async fn keyed_writes_keep_the_sync_state_and_aliases_alike() {
    let stores = open_stores().await;
    let ids = populate(&stores).await;
    let snapshot = |pool: sqlx::AnyPool| async move {
        let accounts: Vec<(String, String, Option<String>)> = sqlx::query(
            "SELECT provider, account_key, email FROM chat_accounts ORDER BY provider, account_key",
        )
        .fetch_all(&pool)
        .await
        .expect("accounts")
        .iter()
        .map(|r| (r.get("provider"), r.get("account_key"), r.get("email")))
        .collect();
        let syncs: Vec<(String, String, String, Option<String>, String)> = sqlx::query(
            "SELECT provider, account_key, provider_conversation_id, session_id, body_state \
             FROM chat_sync_conversations ORDER BY provider, account_key, provider_conversation_id",
        )
        .fetch_all(&pool)
        .await
        .expect("sync rows")
        .iter()
        .map(|r| {
            (
                r.get("provider"),
                r.get("account_key"),
                r.get("provider_conversation_id"),
                r.get("session_id"),
                r.get("body_state"),
            )
        })
        .collect();
        (accounts, syncs)
    };
    let [left_pool, right_pool] = stores.state_pools();
    let left_state = snapshot(left_pool.clone()).await;
    assert!(
        !left_state.0.is_empty() && !left_state.1.is_empty(),
        "the corpus keys sessions"
    );
    assert_eq!(
        left_state,
        snapshot(right_pool.clone()).await,
        "the same sync state"
    );

    // An alias, as the open-time duplicate merge records one.
    for pool in stores.state_pools() {
        sqlx::query(
            "INSERT INTO chat_session_aliases (old_session_id, session_id, merged_at) \
             VALUES ('merged-away-1', 'chat-claude-1', '2026-10-20T00:00:00.000Z')",
        )
        .execute(pool)
        .await
        .expect("alias");
    }
    let [left, right] = stores.both();
    let resolved = right.get_session("merged-away-1").await.expect("get").expect("resolved");
    assert_eq!(resolved.session_id, "chat-claude-1");
    let mut via_alias = corpus().remove(1);
    via_alias.session_id = "merged-away-1".to_string();
    via_alias.provider_conversation_id = Some("claude-conv-8".to_string());
    via_alias.payload.title = "Written through the alias".to_string();
    assert_eq!(
        left.upsert_session(&via_alias).await.expect("SDS8 write"),
        right.upsert_session(&via_alias).await.expect("SDS3 write"),
    );
    assert_same_reads(left, right, &[ids[1].clone(), "merged-away-1".to_string()]).await;
    assert_eq!(
        snapshot(left_pool.clone()).await,
        snapshot(right_pool.clone()).await
    );
}

/// The conversation-model reads of Agent Harbor's own sources
/// (`/api/v1/history/*`) answer the same from the SDS3 store, whose writes
/// keep each session's conversation in step, as from the SDS8 store, which
/// derives them from `chat_sessions`.
#[tokio::test]
async fn the_own_source_conversations_follow_the_records() {
    let stores = open_stores().await;
    let ids = populate(&stores).await;
    let legacy = EncryptedHistoryStore::new(stores.legacy.clone());
    let sds3: &dyn HistoryStore = &stores.sds3;
    let filters = [
        HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]),
        HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE]),
        HistoryFilter::of_sources(&[SESSION_HISTORY_SOURCE]),
    ];
    for filter in &filters {
        assert_eq!(
            legacy.sources(filter).await.expect("sources"),
            sds3.sources(filter).await.expect("sources")
        );
        assert_eq!(
            legacy.conversations(filter, 50).await.expect("list"),
            sds3.conversations(filter, 50).await.expect("list")
        );
        for id in &ids {
            assert_eq!(
                legacy.transcript(id, filter).await.expect("transcript"),
                sds3.transcript(id, filter).await.expect("transcript"),
                "transcript {id}"
            );
        }
        for text in ["lifetimes", "sourdough levain", "tokio", "borrowck"] {
            let query = HistoryQuery::parse(text).expect("query");
            let left = legacy.search(&query, filter, 10, &Unfiltered).await.expect("search");
            let right = sds3.search(&query, filter, 10, &Unfiltered).await.expect("search");
            assert_eq!(left.hits, right.hits, "history search {text:?}");
        }
    }
}

/// FSA12: `history.sqlite` holds tenant zero's one member only, so another
/// scope is refused, as the SDS8 store over SQLite refuses it.
#[tokio::test]
async fn both_stores_refuse_another_tenant() {
    let stores = open_stores().await;
    let other = HistoryScope::new("org-fixture", "member-fixture").expect("scope");
    let left = stores
        .legacy
        .clone()
        .for_scope(other.clone())
        .await
        .err()
        .expect("SDS8 refuses");
    let right = stores.sds3.clone().for_scope(&other).expect_err("SDS3 refuses");
    assert!(matches!(left, ChatHistoryError::ScopeRefused(_)));
    assert!(matches!(right, ChatHistoryError::ScopeRefused(_)));
    assert!(stores.sds3.clone().for_scope(&HistoryScope::single_user()).is_ok());
}

/// The migration carries every chat-session record: the migrated
/// `history.sqlite`, with the sync state left in `daemon.sqlite`, reads
/// through the seam as the pre-migration backup does; a second run copies
/// nothing.
#[tokio::test]
async fn migration_carries_the_chat_session_records() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let ids = {
        let db = Database::open_sqlite_path(&daemon, &PoolConfig::default()).await.expect("open");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes(MASTER_KEY),
        )
        .await
        .expect("open the SDS8 store");
        let mut ids = Vec::new();
        for req in corpus() {
            ids.push(store.upsert_session(&req).await.expect("write"));
        }
        ids.push(store.index_coding_session(&coding()).await.expect("coding"));
        ids
    };
    let key = history_database_key(&SymmetricKey::from_bytes(MASTER_KEY));
    let first = migrate_history(
        &daemon,
        SymmetricKey::from_bytes(MASTER_KEY),
        &history,
        key.clone(),
    )
    .await
    .expect("migrate");
    // Four of the corpus's writes update a stored session, so eight are stored.
    let stored: std::collections::BTreeSet<&String> = ids.iter().collect();
    assert_eq!(stored.len(), 8);
    assert_eq!(first.sessions_copied, 8, "every stored session is carried");
    assert_eq!(first.sessions_skipped, 0);
    let second = migrate_history(
        &daemon,
        SymmetricKey::from_bytes(MASTER_KEY),
        &history,
        key.clone(),
    )
    .await
    .expect("migrate again");
    assert_eq!(
        (second.sessions_copied, second.copied),
        (0, 0),
        "a second run copies nothing"
    );

    let backup_db = Database::open_sqlite_path(
        first.backup_path.as_deref().expect("backup"),
        &PoolConfig::default(),
    )
    .await
    .expect("open the backup");
    let backup = EncryptedChatHistoryStore::open_with_master_key(
        backup_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the backup store");
    let state_db = Database::open_sqlite_path(&daemon, &PoolConfig::default()).await.expect("open");
    let migrated = Fts5HistoryStore::open(&history, key)
        .await
        .expect("open history.sqlite")
        .with_sync_state(state_db.pool().clone())
        .await
        .expect("attach the sync state");
    assert_same_reads(&backup, &migrated, &ids).await;
}
