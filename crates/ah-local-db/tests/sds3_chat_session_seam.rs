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
    AccountSighting, BundleExportFilter, BundleHeader, BundleTrust, ChatAeadCipher, ChatCitation,
    ChatConversationPayload, ChatHistoryError, ChatHistoryFilter, ChatHistoryHasFeature,
    ChatModelFacetCache, ChatOrigin, ChatOriginFilter, ChatOriginKind, ChatRole, ChatSearchHit,
    ChatSearchQuery, ChatSessionAccount, ChatSourceCapture, ChatSurface, ChatTurn,
    CodingSessionIndexInput, CompleteListing, EncryptedChatHistoryStore, EnvelopeInput,
    EnvelopePage, HistoryScope, ParsedBundle, SessionKind, SessionKindFilter, SyncFailureKind,
    SyncQueueOptions, SyncReadFailure, SyncReadWrite, UpsertChatSessionRequest, export_bundle_from,
    import_bundle_into,
};
use ah_local_db::history::conversation::{LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE};
use ah_local_db::history::migration::migrate_history;
use ah_local_db::history::query::HistoryQuery;
use ah_local_db::history::{
    ChatSessionStore, EncryptedHistoryStore, Fts5HistoryStore, HistoryFilter, HistoryStore,
    OpenRepairReport, Unfiltered, history_database_key,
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

    /// The SDS8 store's records pool (its `daemon.sqlite`).
    fn legacy_pool(&self) -> &sqlx::AnyPool {
        self._legacy_db.pool()
    }

    /// Each store's sync-state pool: the SDS8 store's own `daemon.sqlite`,
    /// and the one attached to `history.sqlite`.
    fn state_pools(&self) -> [&sqlx::AnyPool; 2] {
        [self._legacy_db.pool(), self._state_db.pool()]
    }
}

/// Open (or reopen) the SDS3 store under `dir` with the sync state of
/// `state_db`, as the daemon will: the SDS8 store over `daemon.sqlite`
/// carries the sync state, `history.sqlite` the records.
async fn open_sds3(dir: &std::path::Path, state_db: &Database) -> Fts5HistoryStore {
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        state_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the sync state");
    Fts5HistoryStore::open(
        &dir.join("state/history.sqlite"),
        history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite")
    .with_sync_state(sync)
    .await
    .expect("attach the sync state")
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
    let sds3 = open_sds3(dir.path(), &state_db).await;
    Stores {
        _dir: dir,
        _legacy_db: legacy_db,
        _state_db: state_db,
        legacy,
        sds3,
    }
}

/// A chat-history search's hits as the two stores must agree on them: the
/// same sessions, snippets and matched turns. Since SDS30 the SDS8 store has
/// no index and scores BM25 over the sessions it scans, while the SDS3 store
/// scores over its segment index's candidates, so the scores, and with them
/// the order of the hits, differ by design
/// (`specs/Encrypted-Chat-History-Database.md`, "Dropping the blind indices
/// (SDS30)").
fn same_hits(mut hits: Vec<ChatSearchHit>) -> Vec<ChatSearchHit> {
    for hit in &mut hits {
        hit.bm25_score = 0.0;
    }
    hits.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    hits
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
                        same_hits(left.search_unified(&search, kind).await.expect("search")),
                        same_hits(right.search_unified(&search, kind).await.expect("search")),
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
            same_hits(left.search(&all).await.expect("search")),
            same_hits(right.search(&all).await.expect("search"))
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
            // Since SDS30 the SDS8 store ranks the conversations it lists
            // (no index narrows them) while the SDS3 store ranks its index's
            // candidates, so the scores, and the order they give, differ by
            // design; the hits themselves must not.
            let found = |hits: &[_]| {
                let mut found: Vec<(String, String, String)> = hits
                    .iter()
                    .map(
                        |hit: &ah_local_db::history::conversation::HistorySearchHit| {
                            (
                                format!("{:?}", hit.conversation),
                                format!("{:?}", hit.matched_message),
                                hit.snippet.clone(),
                            )
                        },
                    )
                    .collect();
                found.sort();
                found
            };
            assert_eq!(
                found(&left.hits),
                found(&right.hits),
                "history search {text:?}"
            );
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
/// through the seam as the pre-migration database does; a second run copies
/// nothing.
///
/// The pre-migration database is a snapshot this test takes with `VACUUM
/// INTO` (<https://www.sqlite.org/lang_vacuum.html#vacuuminto>) before
/// migrating: the migration's own `*.pre-sds3.bak` is removed once its copy
/// verifies, as a plaintext copy of `daemon.sqlite` must not outlive it.
#[tokio::test]
async fn migration_carries_the_chat_session_records() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = dir.path().join("daemon.sqlite");
    let history = dir.path().join("history.sqlite");
    let reference = dir.path().join("pre-migration-reference.sqlite");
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
        sqlx::query("VACUUM INTO ?")
            .bind(reference.display().to_string())
            .execute(db.pool())
            .await
            .expect("snapshot the pre-migration database");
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

    let removed = first.backup_path.as_deref().expect("a backup was taken");
    assert!(
        !removed.exists(),
        "a verified migration removes its plaintext backup {}",
        removed.display()
    );
    let backup_db = Database::open_sqlite_path(&reference, &PoolConfig::default())
        .await
        .expect("open the pre-migration snapshot");
    let backup = EncryptedChatHistoryStore::open_with_master_key(
        backup_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the backup store");
    let state_db = Database::open_sqlite_path(&daemon, &PoolConfig::default()).await.expect("open");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        state_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the sync state");
    let migrated = Fts5HistoryStore::open(&history, key)
        .await
        .expect("open history.sqlite")
        .with_sync_state(sync)
        .await
        .expect("attach the sync state");
    assert_same_reads(&backup, &migrated, &ids).await;
}

// ===========================================================================
// SDS3 cutover step 2, second part: the structured reads, the backfill's
// sync state machine, the open-time steps and their repair, and bundles.
// ===========================================================================

/// Reopen both stores over the same files, as a restart does: each runs its
/// open-time steps again.
async fn reopen(stores: &Stores) -> (EncryptedChatHistoryStore, Fts5HistoryStore) {
    let legacy = EncryptedChatHistoryStore::open_with_master_key(
        stores._legacy_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("reopen the SDS8 store");
    let sds3 = open_sds3(stores._dir.path(), &stores._state_db).await;
    (legacy, sds3)
}

/// The sync state of a `daemon.sqlite`: accounts with their labels, sync rows
/// with their links and states, aliases.
type SyncSnapshot = (
    Vec<(String, String, Option<String>)>,
    Vec<(String, String, String, Option<String>, String)>,
    Vec<(String, String)>,
);

async fn sync_snapshot(pool: &sqlx::AnyPool) -> SyncSnapshot {
    let accounts = sqlx::query(
        "SELECT provider, account_key, email FROM chat_accounts ORDER BY provider, account_key",
    )
    .fetch_all(pool)
    .await
    .expect("accounts")
    .iter()
    .map(|r| (r.get("provider"), r.get("account_key"), r.get("email")))
    .collect();
    let syncs = sqlx::query(
        "SELECT provider, account_key, provider_conversation_id, session_id, body_state \
         FROM chat_sync_conversations ORDER BY provider, account_key, provider_conversation_id",
    )
    .fetch_all(pool)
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
    let aliases = sqlx::query(
        "SELECT old_session_id, session_id FROM chat_session_aliases ORDER BY old_session_id",
    )
    .fetch_all(pool)
    .await
    .expect("aliases")
    .iter()
    .map(|r| (r.get("old_session_id"), r.get("session_id")))
    .collect();
    (accounts, syncs, aliases)
}

/// The conversation-model reads of the own sources, from both stores.
async fn assert_same_own_sources(
    stores: &Stores,
    legacy: &EncryptedChatHistoryStore,
    sds3: &Fts5HistoryStore,
) {
    let legacy = EncryptedHistoryStore::new(legacy.clone());
    let sds3: &dyn HistoryStore = sds3;
    let filter = HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE]);
    assert_eq!(
        legacy.sources(&filter).await.expect("sources"),
        sds3.sources(&filter).await.expect("sources")
    );
    assert_eq!(
        legacy.conversations(&filter, 100).await.expect("list"),
        sds3.conversations(&filter, 100).await.expect("list")
    );
    let _ = stores;
}

fn structured_filters() -> Vec<ChatHistoryFilter> {
    let after = chrono::DateTime::parse_from_rfc3339("2026-10-06T00:00:00Z")
        .expect("time")
        .with_timezone(&chrono::Utc);
    vec![
        ChatHistoryFilter::default(),
        ChatHistoryFilter {
            kinds: vec![SessionKind::Chat],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            kinds: vec![SessionKind::Coding],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            providers: vec!["ChatGPT".to_string(), "gemini".to_string()],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            not_providers: vec!["local".to_string()],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            accounts: vec!["FIXTURE.ADA@example.invalid".to_string()],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            profiles: vec!["work".to_string(), "laptop".to_string()],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            origins: vec![ChatOriginKind::AgentAsk],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            model_prefixes: vec!["fixture".to_string()],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            has: vec![ChatHistoryHasFeature::Citations],
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            updated_after: Some(after),
            ..ChatHistoryFilter::default()
        },
        ChatHistoryFilter {
            updated_before: Some(after),
            kinds: vec![SessionKind::Chat],
            ..ChatHistoryFilter::default()
        },
    ]
}

/// The WebUI sidebar's reads (`GET /api/v1/chat-history/sessions` with
/// structured filters, its search, `GET /api/v1/chat-history/facets`) and
/// what `ah chat-history status` reads of the records answer the same from
/// both stores.
#[tokio::test]
async fn structured_reads_facets_and_status_counts_match() {
    let stores = open_stores().await;
    populate(&stores).await;
    let [left, right] = stores.both();
    for filter in structured_filters() {
        for limit in [1usize, 2, 50] {
            assert_eq!(
                left.list_sessions_structured(&filter, limit).await.expect("list"),
                right.list_sessions_structured(&filter, limit).await.expect("list"),
                "structured list {filter:?} {limit}"
            );
        }
        for text in [
            "lifetimes",
            "rust borrowck",
            "life",
            "sourdough",
            "tokio",
            "the",
            "   ",
        ] {
            let pairs = |hits: Vec<ah_local_db::chat_history::ChatStructuredSearchHit>| {
                let mut pairs = hits
                    .into_iter()
                    .map(|mut h| {
                        h.hit.bm25_score = 0.0;
                        (h.hit, h.session)
                    })
                    .collect::<Vec<_>>();
                pairs.sort_by(|a, b| a.0.session_id.cmp(&b.0.session_id));
                pairs
            };
            assert_eq!(
                pairs(left.search_sessions_structured(text, &filter, 10).await.expect("search")),
                pairs(right.search_sessions_structured(text, &filter, 10).await.expect("search")),
                "structured search {text:?} {filter:?}"
            );
        }
    }
    let (left_cache, right_cache) = (ChatModelFacetCache::new(), ChatModelFacetCache::new());
    let facets = left.facets(&left_cache).await.expect("facets");
    assert!(
        !facets.models.is_empty() && !facets.accounts.is_empty(),
        "{facets:?}"
    );
    assert_eq!(facets, right.facets(&right_cache).await.expect("facets"));
    // A write changes the model facet in both, through their caches.
    let mut more = corpus().remove(9);
    more.session_id = "webui-2".to_string();
    more.payload.model = Some("another-model".to_string());
    left.upsert_session(&more).await.expect("write");
    right.upsert_session(&more).await.expect("write");
    let again = left.facets(&left_cache).await.expect("facets");
    assert_ne!(again.models, facets.models);
    assert_eq!(again, right.facets(&right_cache).await.expect("facets"));
    assert_eq!(left_cache.computations(), right_cache.computations());

    assert_eq!(
        left.chat_session_counts().await.expect("counts"),
        right.chat_session_counts().await.expect("counts")
    );
    assert_eq!(
        left.coding_session_count().await.expect("count"),
        right.coding_session_count().await.expect("count")
    );
    assert_eq!(
        left.conflicting_account_conversations().await.expect("conflicts"),
        right.conflicting_account_conversations().await.expect("conflicts")
    );
    // What a backfill's snapshot call returns, and what search covers,
    // agree: neither store keeps a snapshot (SDS30).
    assert_eq!(
        left.save_fts_snapshot("latest").await.expect("save"),
        right.save_fts_snapshot("latest").await.expect("save")
    );
    assert_eq!(
        left.search_index_summary("latest").await.expect("summary"),
        right.search_index_summary("latest").await.expect("summary")
    );
}

fn envelope(id: &str, updated_at: &str) -> EnvelopeInput {
    EnvelopeInput {
        id: id.to_string(),
        title: Some(format!("Listed {id}")),
        model: Some("gpt-fixture".to_string()),
        created_at: Some("2026-10-01T00:00:00.000Z".to_string()),
        updated_at: Some(updated_at.to_string()),
        archived: false,
        account_context: "personal".to_string(),
        context_rank: 0,
    }
}

const ADA: &str = "user-FixtureAdaAccount0000001";

/// The read queue of the fixture ChatGPT account.
async fn fetch_queue(
    store: &dyn ChatSessionStore,
    key: &str,
    options: &SyncQueueOptions,
) -> Vec<ah_local_db::chat_history::SyncQueueItem> {
    store
        .sync_state()
        .expect("sync state")
        .sync_fetch_queue("chatgpt", key, "default", options)
        .await
        .expect("queue")
}

/// The backfill's sync state machine through the seam: a listing page with
/// a sighting that relabels the account, the read queue, reads that are
/// written, unchanged and kept-captured, and a complete listing. Both stores
/// answer the same, leave the same sync state, relabel the same sessions,
/// and the SDS3 store's own-source conversations follow the new label.
#[tokio::test]
async fn the_backfill_sync_machine_runs_alike() {
    let stores = open_stores().await;
    populate(&stores).await;
    let key = format!("id:{ADA}");
    let listed_at = chrono::Utc::now();
    let items = vec![
        envelope("c-0001", "2026-11-01T00:00:00.000Z"),
        envelope("c-0002", "2026-11-02T00:00:00.000Z"),
    ];
    for (n, store) in stores.both().into_iter().enumerate() {
        let page = EnvelopePage {
            provider: "chatgpt",
            account_key: &key,
            profile_name: "default",
            sighting: Some(AccountSighting {
                provider_account_id: ADA,
                email: Some("fixture.ada.renamed@example.invalid"),
            }),
            items: &items,
            listed_at,
        };
        let comparison = store.apply_envelope_page(&page).await.expect("page");
        assert_eq!(comparison.new_count, 1, "store {n}: c-0002 is new");
    }
    let [left, right] = stores.both();
    let session = right.get_session("chat-gpt-1").await.expect("get").expect("stored");
    assert_eq!(
        session.account_email(),
        Some("fixture.ada.renamed@example.invalid")
    );
    assert_same_reads(left, right, &["chat-gpt-1".to_string()]).await;
    assert_same_own_sources(&stores, &stores.legacy, &stores.sds3).await;
    let [lp, rp] = stores.state_pools();
    assert_eq!(sync_snapshot(lp).await, sync_snapshot(rp).await);

    let options = SyncQueueOptions {
        force: false,
        retry_unreadable: false,
        unversioned_refresh: chrono::Duration::days(7),
        now: chrono::Utc::now(),
    };
    let left_queue = fetch_queue(left, &key, &options).await;
    assert!(!left_queue.is_empty());
    assert_eq!(left_queue, fetch_queue(right, &key, &options).await);

    // A read of the new conversation, then the same content again
    // (unversioned: unchanged), then a page-scraped copy over the captured
    // session (kept).
    let mut read_req = request(
        "chat-gpt-2",
        "chatgpt",
        "default",
        Some("c-0002"),
        backfill(),
        Some((&key, None)),
        "Listed c-0002",
        vec![turn(
            0,
            ChatRole::User,
            "a freshly read conversation body",
            None,
        )],
        20,
    );
    read_req.source = Some(ChatSourceCapture {
        provider: "chatgpt".to_string(),
        schema: "chatgpt.backend-api.conversation/v1".to_string(),
        captured_at: "2026-11-02T00:00:00Z".to_string(),
        body: "{}".to_string(),
    });
    let read = |pre: Option<&str>, page_only: bool| SyncReadWrite {
        provider: "chatgpt".to_string(),
        account_key: key.clone(),
        conversation_id: "c-0002".to_string(),
        pre_read_remote_updated_at: pre.map(str::to_string),
        read_at: listed_at,
        page_only: page_only.then_some(SyncReadFailure {
            status: 0,
            kind: SyncFailureKind::PageOnly,
        }),
    };
    let mut scraped = read_req.clone();
    scraped.source = None;
    for (req, read) in [
        (&read_req, read(Some("2026-11-02T00:00:00.000Z"), false)),
        (&read_req, read(None, false)),
        (&scraped, read(None, true)),
    ] {
        assert_eq!(
            left.store_sync_read(req, &read).await.expect("read"),
            right.store_sync_read(req, &read).await.expect("read"),
        );
        assert_eq!(sync_snapshot(lp).await, sync_snapshot(rp).await);
    }
    for store in stores.both() {
        let listing = CompleteListing {
            provider: "chatgpt",
            account_key: &key,
            account_context: "personal",
            started_at: listed_at,
            completed_at: listed_at,
            count: 2,
            order_held: true,
            may_mark_gone: true,
        };
        store
            .sync_state()
            .expect("sync state")
            .record_complete_listing(&listing)
            .await
            .expect("complete listing");
    }
    assert_eq!(sync_snapshot(lp).await, sync_snapshot(rp).await);
    assert_same_reads(
        left,
        right,
        &["chat-gpt-1".to_string(), "chat-gpt-2".to_string()],
    )
    .await;
    assert_same_own_sources(&stores, &stores.legacy, &stores.sds3).await;
}

/// The open-time duplicate merge and seeding run alike over both stores'
/// records: two sessions of one conversation (as an older release left
/// them) merge into the same winner with the same alias, and sessions whose
/// sync rows are gone are seeded again.
#[tokio::test]
async fn the_open_time_merge_and_seeding_run_alike() {
    let stores = open_stores().await;
    populate(&stores).await;
    let key = format!("id:{ADA}");
    let mut second = request(
        "chat-gpt-dup",
        "chatgpt",
        "default",
        Some("c-dup-other"),
        backfill(),
        Some((&key, None)),
        "A duplicate of the lifetimes chat",
        vec![turn(
            0,
            ChatRole::User,
            "duplicate body about lifetimes",
            None,
        )],
        21,
    );
    second.source = None;
    let [left, right] = stores.both();
    left.upsert_session(&second).await.expect("write");
    right.upsert_session(&second).await.expect("write");
    // An older release could store two sessions of one conversation; make
    // the second one name the first one's conversation, in each store's
    // records, and drop the sync rows the seeding restores.
    for pool in [stores.legacy_pool(), stores.sds3.pool()] {
        sqlx::query(
            "UPDATE chat_sessions SET provider_conversation_id = 'c-0001' \
             WHERE session_id = 'chat-gpt-dup'",
        )
        .execute(pool)
        .await
        .expect("make a duplicate");
    }
    for pool in stores.state_pools() {
        sqlx::query("DELETE FROM chat_sync_conversations WHERE provider = 'claude'")
            .execute(pool)
            .await
            .expect("drop sync rows");
    }
    let (legacy, sds3) = reopen(&stores).await;
    let left: &dyn ChatSessionStore = &legacy;
    let right: &dyn ChatSessionStore = &sds3;
    assert_eq!(left.open_report(), right.open_report());
    assert_eq!(
        left.open_report().rows_removed(),
        1,
        "{:?}",
        left.open_report()
    );
    assert_eq!(left.open_report().seeded, 1);
    assert_eq!(sds3.repair_report(), &OpenRepairReport::default());
    let [lp, rp] = stores.state_pools();
    let snapshot = sync_snapshot(lp).await;
    assert_eq!(
        snapshot.2,
        vec![("chat-gpt-dup".to_string(), "chat-gpt-1".to_string())]
    );
    assert_eq!(snapshot, sync_snapshot(rp).await);
    assert_same_reads(
        left,
        right,
        &[
            "chat-gpt-1".to_string(),
            "chat-gpt-dup".to_string(),
            "chat-claude-1".to_string(),
        ],
    )
    .await;
    assert_same_own_sources(&stores, &legacy, &sds3).await;
}

/// The two-file commit window (SDS3 cutover step 2, item 3): a write
/// commits `history.sqlite`, then `daemon.sqlite`; a crash between the two
/// commits is simulated by taking out of the sync state exactly what the
/// lost commit wrote (the new account row and the session's sync row; a
/// relabelling's new account label). Reopening repairs it: the account row
/// is restored with the session's label, the sync row is seeded, and the
/// sessions take their account's label again, their conversations with
/// them.
#[tokio::test]
async fn a_crash_between_the_two_commits_is_repaired_at_open() {
    let stores = open_stores().await;
    populate(&stores).await;
    let right: &dyn ChatSessionStore = &stores.sds3;
    let [_, state] = stores.state_pools();
    // 1. A new account's first session, its sync-state commit lost.
    let fresh = request(
        "chat-claude-new",
        "claude",
        "default",
        Some("claude-conv-new"),
        backfill(),
        Some((
            "id:9a8b7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d",
            Some("fixture.new@example.invalid"),
        )),
        "A conversation of a new account",
        vec![turn(
            0,
            ChatRole::User,
            "a fresh account's first conversation",
            None,
        )],
        22,
    );
    right.upsert_session(&fresh).await.expect("write");
    // The SDS8 store, which has no window, gets the same write; the lost
    // relabelling below leaves it at the account's earlier label, the label
    // the repair restores.
    stores.legacy.upsert_session(&fresh).await.expect("write");
    let after_write = sync_snapshot(state).await;
    sqlx::query("DELETE FROM chat_sync_conversations WHERE session_id = 'chat-claude-new'")
        .execute(state)
        .await
        .expect("lose the sync row");
    sqlx::query(
        "DELETE FROM chat_accounts WHERE account_key = 'id:9a8b7c6d-5e4f-4a3b-9c2d-1e0f9a8b7c6d'",
    )
    .execute(state)
    .await
    .expect("lose the account row");
    // 2. A relabelling whose account label never reached the sync state.
    let key = format!("id:{ADA}");
    let page = EnvelopePage {
        provider: "chatgpt",
        account_key: &key,
        profile_name: "default",
        sighting: Some(AccountSighting {
            provider_account_id: ADA,
            email: Some("fixture.ada.lost@example.invalid"),
        }),
        items: &[],
        listed_at: chrono::Utc::now(),
    };
    right.apply_envelope_page(&page).await.expect("page");
    sqlx::query(
        "UPDATE chat_accounts SET email = 'fixture.ada@example.invalid' WHERE account_key = ?",
    )
    .bind(&key)
    .execute(state)
    .await
    .expect("lose the label");

    let (_, reopened) = reopen(&stores).await;
    assert_eq!(
        reopened.repair_report(),
        &OpenRepairReport {
            accounts_restored: 1,
            labels_restored: 1,
        }
    );
    assert_eq!(
        reopened.open_report().seeded,
        1,
        "the lost sync row is seeded"
    );
    let repaired = sync_snapshot(state).await;
    assert_eq!(
        repaired.0, after_write.0,
        "the account rows are as the write left them"
    );
    assert!(
        repaired.1.iter().any(|row| row.3.as_deref() == Some("chat-claude-new")),
        "the session is linked again"
    );
    let reopened: &dyn ChatSessionStore = &reopened;
    let gpt = reopened.get_session("chat-gpt-1").await.expect("get").expect("stored");
    assert_eq!(
        gpt.account_email(),
        Some("fixture.ada@example.invalid"),
        "the account's label"
    );
    let fresh = reopened.get_session("chat-claude-new").await.expect("get").expect("stored");
    assert_eq!(fresh.account_email(), Some("fixture.new@example.invalid"));
    // The repaired store reads as the SDS8 store, which never had the window.
    assert_same_reads(
        &stores.legacy,
        reopened,
        &["chat-gpt-1".to_string(), "chat-claude-new".to_string()],
    )
    .await;
    let legacy = EncryptedHistoryStore::new(stores.legacy.clone());
    let sds3: &dyn HistoryStore = &stores.sds3;
    let filter = HistoryFilter::of_sources(&[LLM_CHAT_HISTORY_SOURCE]);
    assert_eq!(
        legacy.transcript("chat-gpt-1", &filter).await.expect("transcript"),
        sds3.transcript("chat-gpt-1", &filter).await.expect("transcript"),
        "the conversation took the account's label again"
    );
    // A second open finds nothing more to repair.
    let (_, again) = reopen(&stores).await;
    assert_eq!(again.repair_report(), &OpenRepairReport::default());
}

/// A vault identity for the bundle cases: real X25519 and Ed25519 keypairs.
struct Identity {
    x25519: ah_vault_crypto::wrap::RecipientKeypair,
    ed25519: ah_vault_crypto::sign::ProvenanceSigner,
}

impl Identity {
    fn new() -> Self {
        Self {
            x25519: ah_vault_crypto::wrap::RecipientKeypair::generate(),
            ed25519: ah_vault_crypto::sign::ProvenanceSigner::generate(),
        }
    }

    fn header(&self) -> BundleHeader {
        BundleHeader {
            source_device: "device-fixture".to_string(),
            recipient_device: "device-fixture-b".to_string(),
            recipient_x25519_public: self.x25519.public().to_bytes(),
            signer_ed25519_public: self.ed25519.verifying_key().to_bytes(),
            created_at_ms: 1_790_000_000_000,
            session_count: 0,
        }
    }

    fn trust(&self) -> BundleTrust {
        BundleTrust {
            x25519_public: self.x25519.public().to_bytes(),
            ed25519_public: self.ed25519.verifying_key().to_bytes(),
        }
    }
}

/// Bundles through the seam: both stores export the same entries, and a
/// bundle imported into each (dry run, real, again, and over a changed
/// session) gives the same reports and the same stores.
#[tokio::test]
async fn bundles_export_and_import_alike() {
    let stores = open_stores().await;
    populate(&stores).await;
    let identity = Identity::new();
    let [left, right] = stores.both();
    let filter = BundleExportFilter::default();
    let mut entries = Vec::new();
    for store in [left, right] {
        let bundle = export_bundle_from(store, &filter, identity.header(), |digest| {
            Ok(identity.ed25519.sign_chat_history_bundle(digest))
        })
        .await
        .expect("export");
        let verified = ParsedBundle::parse(&bundle.bytes)
            .expect("parse")
            .verify(&identity.trust(), |wrapped| {
                ah_vault_crypto::wrap::unwrap_with_recipient(&identity.x25519, wrapped)
                    .map_err(|e| e.to_string())
            })
            .expect("verify");
        let read: Vec<_> = (0..verified.len()).map(|i| verified.entry(i).expect("entry")).collect();
        entries.push((
            bundle.session_count,
            bundle.with_source_count,
            read,
            bundle.bytes,
        ));
    }
    let (count, with_source, left_entries, bytes) = entries.remove(0);
    let (right_count, right_source, right_entries, _) = entries.remove(0);
    assert!(count > 0);
    assert_eq!(
        (count, with_source, &left_entries),
        (right_count, right_source, &right_entries)
    );

    // Import into two fresh stores.
    let targets = open_stores().await;
    let verified = ParsedBundle::parse(&bytes)
        .expect("parse")
        .verify(&identity.trust(), |wrapped| {
            ah_vault_crypto::wrap::unwrap_with_recipient(&identity.x25519, wrapped)
                .map_err(|e| e.to_string())
        })
        .expect("verify");
    let [tl, tr] = targets.both();
    for dry_run in [true, false, false] {
        let left = import_bundle_into(tl, &verified, dry_run).await.expect("import");
        let right = import_bundle_into(tr, &verified, dry_run).await.expect("import");
        assert_eq!(left, right, "dry_run={dry_run}");
    }
    let ids: Vec<String> = left_entries.iter().map(|e| e.session_id.clone()).collect();
    assert_same_reads(tl, tr, &ids).await;
    let [lp, rp] = targets.state_pools();
    assert_eq!(sync_snapshot(lp).await, sync_snapshot(rp).await);
}
