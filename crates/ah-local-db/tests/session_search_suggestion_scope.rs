// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the coding-session search's did-you-mean suggestions may name
//! (`vocabulary-trigrams`; `specs/Encrypted-Chat-History-Database.md`,
//! "Index features are configurable"; `specs/Hub-Synced-Session-Search.md`
//! § "The `source:` key on the hub", "Who sees chat hits"; issue
//! `issues/2026-12-10-session-search-did-you-mean-suggestions-name-words-from-chats-deleted-sessions-and-other-teams-sessions.org`).
//!
//! The vocabulary the suggestions are drawn from only grows: a word stays
//! in it after every entry that held it is gone, and on SQLite it also
//! holds the words of the tenant's chats (`llm-chat-history`), which the
//! session search (`session-history`) does not read. A suggestion is
//! offered only when an entry the search itself reads (its tenant, its
//! source, still indexed) holds the word. Proved here:
//!
//! - a deleted session's word is suggested before the delete and by no
//!   search after it, on PostgreSQL (`PgSessionIndex`) and on SQLite
//!   (`Fts5HistoryStore`), with `vocabulary-trigrams` alone and with every
//!   feature; a word a live entry still holds keeps being suggested (the
//!   control);
//! - on SQLite, a word only a chat of the tenant holds is not suggested to
//!   the session search, while the coding session's own words are.
//!
//! # Mocks
//!
//! One, as in `sds3_session_index_features`: the PostgreSQL database
//! carries a tenant-transaction context that signs nothing
//! (`UnsignedTenantContext`); the ephemeral database has no hosted
//! row-level security to satisfy. Everything else is real: PostgreSQL
//! (`DATABASE_URL`, provided by `scripts/with-ephemeral-postgres.sh`; the
//! PostgreSQL test fails rather than passes vacuously without it), and
//! SQLCipher-keyed `history.sqlite` files in temporary directories. Every
//! session, text and tenant is an invented fixture.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSurface, ChatTurn,
    UpsertChatSessionRequest,
};
use ah_local_db::connection::{PoolConfig, PostgresConfig, SslMode};
use ah_local_db::history::{
    ChatSessionStore, Fts5HistoryStore, HistoryIndexFeatures, PgSessionIndex, SessionIndexStore,
};
use ah_local_db::{
    Database, IndexedTurnKind, SessionIndexDocument, SessionIndexEntry, SessionIndexMetadata,
    SessionIndexQuery, SessionIndexSearch,
};
use ah_vault_crypto::SymmetricKey;
use test_log::TestLog;

const KEY: [u8; 32] = [0x3C; 32];

/// The tenant a chat record of `history.sqlite` belongs to when nothing
/// names another (`chat_sessions.org_id`'s default).
const LOCAL_TENANT: &str = "00000000-0000-0000-0000-000000000000";

/// The word only the session to be deleted holds, and a misspelling of it
/// that is no substring of it (so the vocabulary expansion of a search
/// without `full-trigrams` does not find it as a word).
const DELETED_WORD: &str = "quixotical";
const DELETED_TYPO: &str = "quixotikal";

/// The word a session that stays holds, and its misspelling: the control.
const KEPT_WORD: &str = "lanternfish";
const KEPT_TYPO: &str = "lanternfesh";

/// The word only a chat holds, and its misspelling.
const CHAT_WORD: &str = "zanzibarite";
const CHAT_TYPO: &str = "zanzibarete";

fn vocabulary() -> HistoryIndexFeatures {
    HistoryIndexFeatures {
        vocabulary_trigrams: true,
        ..HistoryIndexFeatures::WORDS_ONLY
    }
}

/// The feature sets that offer suggestions.
fn suggesting_feature_sets() -> [HistoryIndexFeatures; 2] {
    [vocabulary(), HistoryIndexFeatures::ALL]
}

fn doc(org: &str, session: &str, text: &str, seq: i64) -> SessionIndexDocument {
    SessionIndexDocument {
        org_id: org.to_string(),
        session_id: session.to_string(),
        metadata: SessionIndexMetadata {
            title: format!("Fixture {session}"),
            agent: "codex".to_string(),
            created_at: "2026-10-01T10:00:00Z".to_string(),
            updated_at: format!("2026-10-0{}T11:00:00Z", (seq % 9) + 1),
            ..SessionIndexMetadata::default()
        },
        entries: vec![SessionIndexEntry {
            event_idx: Some(1),
            kind: IndexedTurnKind::UserMessage,
            text: text.to_string(),
            created_at: None,
        }],
        urls: Vec::new(),
        source_seq: seq,
    }
}

/// The two entries of `org`: `s-private` holds [`DELETED_WORD`] (and is
/// deleted by the tests), `s-kept` holds [`KEPT_WORD`].
fn corpus(org: &str) -> [SessionIndexDocument; 2] {
    [
        doc(
            org,
            "s-private",
            &format!("draft the {DELETED_WORD} release notes"),
            3,
        ),
        doc(
            org,
            "s-kept",
            &format!("feed the {KEPT_WORD} in the tank"),
            4,
        ),
    ]
}

async fn search(
    index: &dyn SessionIndexStore,
    conn: &mut sqlx::AnyConnection,
    org: &str,
    query: &str,
) -> SessionIndexSearch {
    index
        .search_session_index(
            conn,
            org,
            &SessionIndexQuery {
                query: query.to_string(),
                agent: None,
                limit: 20,
            },
        )
        .await
        .expect("search")
}

/// The suggestions a search of `org` for `query` offers, logged.
async fn suggestions(
    log: &mut TestLog,
    label: &str,
    index: &dyn SessionIndexStore,
    conn: &mut sqlx::AnyConnection,
    org: &str,
    query: &str,
) -> Vec<String> {
    let found = search(index, conn, org, query).await;
    log.record(format!(
        "{label}: {query:?} -> hits {:?}, suggestions {:?}",
        found.hits.iter().map(|hit| hit.session_id.as_str()).collect::<Vec<_>>(),
        found.suggestions
    ));
    found.suggestions
}

/// Index the corpus, prove both typos get their word, delete `s-private`,
/// and prove its word is suggested no more while the kept word still is.
async fn deleted_words_are_not_suggested(
    log: &mut TestLog,
    label: &str,
    index: &dyn SessionIndexStore,
    conn: &mut sqlx::AnyConnection,
    org: &str,
) {
    for entry in corpus(org) {
        index.replace_session_index(conn, &entry).await.expect("index");
    }
    let before = suggestions(log, label, index, conn, org, DELETED_TYPO).await;
    assert!(
        before.iter().any(|word| word == DELETED_WORD),
        "{label}: before the delete, {DELETED_TYPO:?} suggests {DELETED_WORD:?}: {before:?}"
    );
    index.delete_session_index(conn, org, "s-private").await.expect("delete");
    assert_eq!(
        index.session_index_entry(conn, org, "s-private").await.expect("entry"),
        None,
        "{label}: the entry is gone"
    );
    for query in [DELETED_TYPO, DELETED_WORD, "quixotic"] {
        let after = suggestions(log, label, index, conn, org, query).await;
        assert!(
            !after.iter().any(|word| word == DELETED_WORD),
            "{label}: {query:?} suggests {DELETED_WORD:?}, a word only a deleted session held: \
             {after:?}"
        );
    }
    let control = suggestions(log, label, index, conn, org, KEPT_TYPO).await;
    assert!(
        control.iter().any(|word| word == KEPT_WORD),
        "{label}: {KEPT_TYPO:?} still suggests {KEPT_WORD:?}, held by a live entry: {control:?}"
    );
}

/// A tenant-transaction context that signs nothing (see the module's
/// "Mocks").
#[derive(Debug)]
struct UnsignedTenantContext;

#[async_trait::async_trait]
impl ah_local_db::connection::TenantTransactionContext for UnsignedTenantContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

/// The PostgreSQL database of `DATABASE_URL`, migrated.
async fn postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a PostgreSQL database (run under scripts/with-ephemeral-postgres.sh)",
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("open and migrate PostgreSQL")
        .with_tenant_transaction_context(std::sync::Arc::new(UnsignedTenantContext))
}

/// A `history.sqlite` with `features`, and a `daemon.sqlite` whose
/// connection the seam's calls take.
struct Sqlite {
    _dir: tempfile::TempDir,
    store: Fts5HistoryStore,
    daemon: Database,
}

async fn sqlite(features: HistoryIndexFeatures) -> Sqlite {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("daemon.sqlite");
    let store = Fts5HistoryStore::open(
        &dir.path().join("history.sqlite"),
        SymmetricKey::from_bytes(KEY),
    )
    .await
    .expect("history.sqlite");
    store.apply_index_features(features).await.expect("features");
    Sqlite {
        _dir: dir,
        store,
        daemon,
    }
}

#[tokio::test]
async fn a_deleted_sessions_words_are_not_suggested_on_postgres() {
    let mut log = TestLog::new("a_deleted_sessions_words_are_not_suggested_on_postgres");
    let pg = postgres().await;
    for features in suggesting_feature_sets() {
        // A fresh tenant per feature set: the PostgreSQL database is shared.
        let org = uuid::Uuid::new_v4().to_string();
        let index = PgSessionIndex::with_features(features);
        let mut conn = pg.pool().acquire().await.expect("conn");
        let label = format!("postgres {}", features.to_canonical());
        deleted_words_are_not_suggested(&mut log, &label, &index, &mut conn, &org).await;
    }
}

#[tokio::test]
async fn a_deleted_sessions_words_are_not_suggested_on_sqlite() {
    let mut log = TestLog::new("a_deleted_sessions_words_are_not_suggested_on_sqlite");
    for features in suggesting_feature_sets() {
        let lite = sqlite(features).await;
        let mut conn = lite.daemon.pool().acquire().await.expect("conn");
        let label = format!("sqlite {}", features.to_canonical());
        deleted_words_are_not_suggested(&mut log, &label, &lite.store, &mut conn, LOCAL_TENANT)
            .await;
    }
}

/// A chat of the local tenant (`llm-chat-history`) whose answer holds
/// [`CHAT_WORD`].
fn chat() -> UpsertChatSessionRequest {
    let turn = |index: u32, role: ChatRole, content: &str| ChatTurn {
        turn_index: index,
        role,
        content: content.to_string(),
        created_at: Some(format!("2026-11-01T10:0{index}:00+00:00")),
        model: None,
        citations: Vec::new(),
    };
    UpsertChatSessionRequest {
        session_id: "chat-mineral".to_string(),
        provider: "fixture-chat".to_string(),
        profile_name: "default".to_string(),
        provider_conversation_id: None,
        origin: ChatOrigin::Human {
            surface: ChatSurface::Cli,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: "2026-11-01T10:00:00Z".to_string(),
        updated_at: "2026-11-01T10:05:00Z".to_string(),
        payload: ChatConversationPayload {
            title: "A mineral question".to_string(),
            provider_url: None,
            model: Some("fixture-model".to_string()),
            turns: vec![
                turn(0, ChatRole::User, "Which mineral is this?"),
                turn(1, ChatRole::Assistant, &format!("It is {CHAT_WORD}.")),
            ],
            extra_metadata: std::collections::BTreeMap::new(),
        },
        source: None,
        account: None,
    }
}

#[tokio::test]
async fn a_chats_words_are_not_suggested_to_the_session_search_on_sqlite() {
    let mut log = TestLog::new("a_chats_words_are_not_suggested_to_the_session_search_on_sqlite");
    for features in suggesting_feature_sets() {
        let label = format!("sqlite {}", features.to_canonical());
        let lite = sqlite(features).await;
        let mut conn = lite.daemon.pool().acquire().await.expect("conn");
        for entry in corpus(LOCAL_TENANT) {
            lite.store.replace_session_index(&mut conn, &entry).await.expect("index");
        }
        let chats: &dyn ChatSessionStore = &lite.store;
        chats.upsert_session(&chat()).await.expect("store the chat");
        // The chat is stored and indexed: the chat-history search finds it.
        let found = chats
            .search(&ah_local_db::chat_history::ChatSearchQuery {
                query: CHAT_WORD.to_string(),
                ..ah_local_db::chat_history::ChatSearchQuery::default()
            })
            .await
            .expect("chat search");
        assert!(
            found.iter().any(|hit| hit.session_id == "chat-mineral"),
            "{label}: the chat is indexed: {found:?}"
        );
        let leaked = suggestions(
            &mut log,
            &label,
            &lite.store,
            &mut conn,
            LOCAL_TENANT,
            CHAT_TYPO,
        )
        .await;
        assert!(
            !leaked.iter().any(|word| word == CHAT_WORD),
            "{label}: the session search suggests {CHAT_WORD:?}, a word only a chat holds: \
             {leaked:?}"
        );
        let control = suggestions(
            &mut log,
            &label,
            &lite.store,
            &mut conn,
            LOCAL_TENANT,
            KEPT_TYPO,
        )
        .await;
        assert!(
            control.iter().any(|word| word == KEPT_WORD),
            "{label}: {KEPT_TYPO:?} suggests the coding session's {KEPT_WORD:?}: {control:?}"
        );
    }
}
