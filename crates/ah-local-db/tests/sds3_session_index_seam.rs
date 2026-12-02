// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS3 cutover step 2: the coding-session index (`SessionIndexStore`) over
//! the page-encrypted `history.sqlite` (`Fts5HistoryStore`), against the SDS8
//! store, which keeps the entries as `chat_sessions` rows of `daemon.sqlite`
//! (`specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of
//! the history database (SDS2, SDS3)", "The coding-session index", and
//! "The coding-session index moves onto FTS5": the SDS3 store's entries are
//! FTS5 segments, the SDS8 store's blind-index rows).
//!
//! Both stores get the same sessions and recordings in their
//! `daemon.sqlite`, then the same writes through the seam: rebuilds in one
//! transaction and in batches, live appends, a delete, entries of two
//! tenants. Every read is compared: entries, covered sequences, searches
//! (with the agent filter and across tenants), excerpts, both backlog
//! scopes with and without rowless recordings, and the chat-history reads of
//! the coding sessions the entries are. The backlog of the SDS3 store reads
//! `daemon.sqlite` in pages (manager decision, 2026-11-18), so one case has
//! more sessions and recordings than a page holds.
//!
//! No mocks: every store is opened over real SQLite files in temporary
//! directories, `history.sqlite` keyed with SQLCipher. Every session, text
//! and tenant is an invented fixture; no test touches a real user database,
//! the real keyring or the real HOME.

use ah_local_db::chat_history::session_index::SESSION_INDEX_WRITE_BATCH_ROWS;
use ah_local_db::chat_history::{
    ChatOriginFilter, ChatSearchQuery, EncryptedChatHistoryStore, SessionKindFilter,
};
use ah_local_db::history::{
    ChatSessionStore, Fts5HistoryStore, SessionIndexStore, history_database_key,
};
use ah_local_db::{
    Database, IndexedTurnKind, PoolConfig, SessionIndexAppend, SessionIndexAppendOutcome,
    SessionIndexBacklogScope, SessionIndexDocument, SessionIndexEntry, SessionIndexMetadata,
    SessionIndexQuery,
};
use ah_vault_crypto::SymmetricKey;

const MASTER_KEY: [u8; 32] = [0x7B; 32];
const TENANT: &str = "00000000-0000-0000-0000-000000000000";
const OTHER: &str = "0f0f0f0f-0000-4000-8000-00000000000b";

struct Stores {
    _dir: tempfile::TempDir,
    legacy_db: Database,
    state_db: Database,
    legacy: EncryptedChatHistoryStore,
    sds3: Fts5HistoryStore,
}

impl Stores {
    /// Each store with the database its `daemon.sqlite` side is on.
    fn both(&self) -> [(&dyn SessionIndexStore, &Database); 2] {
        [
            (&self.legacy, &self.legacy_db),
            (&self.sds3, &self.state_db),
        ]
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
    let state_db = Database::open_sqlite_path(
        &dir.path().join("state/daemon.sqlite"),
        &PoolConfig::default(),
    )
    .await
    .expect("open the SDS3 daemon.sqlite");
    let sync = EncryptedChatHistoryStore::open_with_master_key(
        state_db.pool().clone(),
        SymmetricKey::from_bytes(MASTER_KEY),
    )
    .await
    .expect("open the sync state");
    let sds3 = Fts5HistoryStore::open(
        &dir.path().join("state/history.sqlite"),
        history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
    )
    .await
    .expect("open history.sqlite")
    .with_sync_state(sync)
    .await
    .expect("attach the sync state");
    Stores {
        _dir: dir,
        legacy_db,
        state_db,
        legacy,
        sds3,
    }
}

/// The same session and recording rows in both `daemon.sqlite` files.
async fn add_session(
    stores: &Stores,
    org: &str,
    id: &str,
    started_at: &str,
    acknowledged: Option<i64>,
) {
    for db in [&stores.legacy_db, &stores.state_db] {
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind("completed")
            .bind(started_at)
            .bind(org)
            .execute(db.pool())
            .await
            .expect("session row");
        if let Some(seq) = acknowledged {
            add_recording(db, id, seq).await;
        }
    }
}

async fn add_recording(db: &Database, id: &str, acknowledged: i64) {
    sqlx::query(
        "INSERT INTO recordings_index (session_id, events_ahr_path, acknowledged_seq) \
         VALUES (?, ?, ?)",
    )
    .bind(id)
    .bind(format!("/fixture/{id}/events.ahr"))
    .bind(acknowledged)
    .execute(db.pool())
    .await
    .expect("recording row");
}

fn doc(
    org: &str,
    session: &str,
    agent: &str,
    texts: &[(IndexedTurnKind, &str)],
    seq: i64,
) -> SessionIndexDocument {
    SessionIndexDocument {
        org_id: org.to_string(),
        session_id: session.to_string(),
        metadata: SessionIndexMetadata {
            title: format!("Fixture session {session}"),
            agent: agent.to_string(),
            model: Some("fixture-model".to_string()),
            repository: Some("fixture/repo".to_string()),
            created_at: "2026-10-01T10:00:00Z".to_string(),
            updated_at: format!("2026-10-0{}T11:00:00Z", (seq % 9) + 1),
            ..SessionIndexMetadata::default()
        },
        entries: texts
            .iter()
            .enumerate()
            .map(|(i, (kind, text))| SessionIndexEntry {
                event_idx: Some(u32::try_from(i + 1).expect("small")),
                kind: *kind,
                text: (*text).to_string(),
                created_at: Some(format!("2026-10-01T10:0{i}:00Z")),
            })
            .collect(),
        urls: vec!["https://example.invalid/fixture".to_string()],
        source_seq: seq,
    }
}

fn corpus() -> Vec<SessionIndexDocument> {
    use IndexedTurnKind::*;
    vec![
        doc(
            TENANT,
            "s-heron",
            "claude-code",
            &[
                (
                    UserMessage,
                    "Plan the heron migration of the sqlite database",
                ),
                (AssistantMessage, "I will migrate the heron tables first."),
                (PullRequestCall, "gh pr create --title 'Heron migration'"),
                (ToolResult, "https://example.invalid/pull/7 created"),
            ],
            4,
        ),
        doc(
            TENANT,
            "s-walrus",
            "codex",
            &[
                (
                    UserMessage,
                    "Why does the walrus parser panic on empty input?",
                ),
                (
                    Thinking,
                    "The walrus parser indexes before checking the length.",
                ),
                (ToolCall, "cargo test -p walrus -- parser"),
                (Log, "thread 'parser' panicked at index out of bounds"),
            ],
            3,
        ),
        doc(
            TENANT,
            "s-lantern",
            "claude-code",
            &[(
                UserMessage,
                "Add a lantern festival page with the heron mascot",
            )],
            2,
        ),
        doc(
            OTHER,
            "s-other",
            "codex",
            &[(UserMessage, "Another tenant's heron migration plan")],
            5,
        ),
    ]
}

/// Every read of the index answers the same from both stores.
async fn assert_same_index_reads(stores: &Stores, ids: &[&str]) {
    let [(left, left_db), (right, right_db)] = stores.both();
    let mut lc = left_db.pool().acquire().await.expect("conn");
    let mut rc = right_db.pool().acquire().await.expect("conn");
    for org in [TENANT, OTHER] {
        for id in ids {
            assert_eq!(
                left.session_index_entry(&mut lc, org, id).await.expect("entry"),
                right.session_index_entry(&mut rc, org, id).await.expect("entry"),
                "entry {org} {id}"
            );
            assert_eq!(
                left.session_index_source_seq(&mut lc, org, id).await.expect("seq"),
                right.session_index_source_seq(&mut rc, org, id).await.expect("seq"),
                "seq {org} {id}"
            );
            for query in ["heron", "walrus parser", "migration plan", "zzz"] {
                assert_eq!(
                    left.session_index_excerpt(&mut lc, org, id, query, 1, 3)
                        .await
                        .expect("excerpt"),
                    right
                        .session_index_excerpt(&mut rc, org, id, query, 1, 3)
                        .await
                        .expect("excerpt"),
                    "excerpt {org} {id} {query:?}"
                );
            }
        }
        for query in [
            "heron",
            "heron migration",
            "walrus parser",
            "pull",
            "the",
            "ab",
            "zzz",
            "",
        ] {
            for agent in [None, Some("codex"), Some("claude-code")] {
                let search = SessionIndexQuery {
                    query: query.to_string(),
                    agent: agent.map(str::to_string),
                    limit: 10,
                };
                // The sessions found, each hit's metadata, and the features
                // are the same. The ranking and the candidate counts are not
                // compared: the SDS8 store verifies its candidates (every
                // 3-gram of every word in its blind index) against their
                // transcripts and ranks by turn, the SDS3 store ranks its
                // candidates (every word in its FTS5 segments) from the index
                // alone (`specs/Encrypted-Chat-History-Database.md`, "Search
                // ranks from the index"; the PostgreSQL seam,
                // `sds3_session_index_features`, compares the ranking too).
                let l = left.search_session_index(&mut lc, org, &search).await.expect("search");
                let r = right.search_session_index(&mut rc, org, &search).await.expect("search");
                let found = |hits: &[ah_local_db::SessionIndexHit]| {
                    let mut found: Vec<(String, SessionIndexMetadata)> = hits
                        .iter()
                        .map(|hit| (hit.session_id.clone(), hit.metadata.clone()))
                        .collect();
                    found.sort_by(|a, b| a.0.cmp(&b.0));
                    found
                };
                assert_eq!(
                    found(&l.hits),
                    found(&r.hits),
                    "search {org} {query:?} {agent:?}"
                );
                assert_eq!(l.truncated, r.truncated, "search {org} {query:?} {agent:?}");
                assert_eq!(l.features, r.features, "search {org} {query:?} {agent:?}");
                assert!(
                    r.candidates <= l.candidates,
                    "search {org} {query:?} {agent:?}"
                );
            }
        }
        for scope in [
            SessionIndexBacklogScope::MissingOrStale,
            SessionIndexBacklogScope::Missing,
        ] {
            for rowless in [false, true] {
                for limit in [1usize, 2, 50] {
                    assert_eq!(
                        left.session_index_backlog_scoped(&mut lc, org, rowless, scope, limit)
                            .await
                            .expect("backlog"),
                        right
                            .session_index_backlog_scoped(&mut rc, org, rowless, scope, limit)
                            .await
                            .expect("backlog"),
                        "backlog {org} {scope:?} rowless={rowless} limit={limit}"
                    );
                }
            }
        }
    }
    // The entries are coding sessions of the chat history too.
    let left: &dyn ChatSessionStore = &stores.legacy;
    let right: &dyn ChatSessionStore = &stores.sds3;
    assert_eq!(
        left.list_sessions(SessionKindFilter::Coding, ChatOriginFilter::All, None, 50)
            .await
            .expect("list"),
        right
            .list_sessions(SessionKindFilter::Coding, ChatOriginFilter::All, None, 50)
            .await
            .expect("list")
    );
    for text in ["heron", "walrus", "lantern festival"] {
        let query = ChatSearchQuery {
            query: text.to_string(),
            origin_filter: ChatOriginFilter::All,
            ..ChatSearchQuery::default()
        };
        // Since SDS30 the SDS8 store scores BM25 over the entries it scans
        // and the SDS3 store over its index's candidates: the scores, and the
        // order they give, differ by design; the hits must not.
        let found = |mut hits: Vec<ah_local_db::chat_history::ChatSearchHit>| {
            for hit in &mut hits {
                hit.bm25_score = 0.0;
            }
            hits.sort_by(|a, b| a.session_id.cmp(&b.session_id));
            hits
        };
        assert_eq!(
            found(left.search_unified(&query, SessionKindFilter::All).await.expect("search")),
            found(right.search_unified(&query, SessionKindFilter::All).await.expect("search")),
            "chat-history search {text:?}"
        );
    }
}

/// The required case: rebuilds, appends, a delete and two tenants through
/// the seam leave both stores answering every read the same.
#[tokio::test]
async fn every_index_operation_matches_the_sds8_store() {
    let stores = open_stores().await;
    // Sessions: indexed, stale (recording ahead of its entry), missing, of
    // the other tenant; recordings without a session row.
    add_session(&stores, TENANT, "s-heron", "2026-10-04T09:00:00Z", Some(4)).await;
    add_session(&stores, TENANT, "s-walrus", "2026-10-03T09:00:00Z", Some(9)).await;
    add_session(&stores, TENANT, "s-lantern", "2026-10-02T09:00:00Z", None).await;
    add_session(
        &stores,
        TENANT,
        "s-missing",
        "2026-10-05T09:00:00Z",
        Some(1),
    )
    .await;
    add_session(&stores, OTHER, "s-other", "2026-10-06T09:00:00Z", Some(5)).await;
    for db in [&stores.legacy_db, &stores.state_db] {
        add_recording(db, "r-rowless-1", 3).await;
        add_recording(db, "r-rowless-2", 0).await;
    }
    let docs = corpus();
    for ((store, db), batches) in stores.both().into_iter().zip([true, false]) {
        for (n, doc) in docs.iter().enumerate() {
            // Half the entries rebuilt in batches, half in one transaction,
            // the other way round in the other store, so either way of
            // writing yields the same entries.
            if (n % 2 == 0) == batches {
                let prepared = store.prepare_session_index(doc).expect("prepare");
                store
                    .replace_session_index_in_batches(db, &prepared, SESSION_INDEX_WRITE_BATCH_ROWS)
                    .await
                    .expect("rebuild in batches");
            } else {
                let mut tx = db.begin_tenant_tx(&doc.org_id).await.expect("tx");
                store.replace_session_index(tx.as_mut(), doc).await.expect("rebuild");
                tx.commit().await.expect("commit");
            }
        }
    }
    let ids = [
        "s-heron",
        "s-walrus",
        "s-lantern",
        "s-other",
        "s-missing",
        "r-rowless-1",
    ];
    assert_same_index_reads(&stores, &ids).await;

    // A live append to the walrus session, twice (the second skips what the
    // first added), and to a session without an entry.
    let append = |seq: i64, texts: &[&str]| SessionIndexAppend {
        org_id: TENANT.to_string(),
        session_id: "s-walrus".to_string(),
        metadata: SessionIndexMetadata {
            model: Some("fixture-model-2".to_string()),
            ..SessionIndexMetadata::default()
        },
        entries: texts
            .iter()
            .enumerate()
            .map(|(i, text)| SessionIndexEntry {
                event_idx: Some(u32::try_from(5 + i).expect("small")),
                kind: IndexedTurnKind::AssistantMessage,
                text: (*text).to_string(),
                created_at: None,
            })
            .collect(),
        urls: vec!["https://example.invalid/walrus".to_string()],
        source_seq: seq,
    };
    for (seq, texts) in [
        (7, vec!["the walrus fix checks the length first"]),
        (
            9,
            vec![
                "the walrus fix checks the length first",
                "and a regression test for empty walrus input",
            ],
        ),
    ] {
        let outcomes: Vec<SessionIndexAppendOutcome> = {
            let mut out = Vec::new();
            for (store, db) in stores.both() {
                out.push(
                    store
                        .append_session_index_retrying(db, &append(seq, &texts), 3)
                        .await
                        .expect("append"),
                );
            }
            out
        };
        assert_eq!(outcomes[0], outcomes[1], "append at {seq}");
    }
    let mut missing = append(2, &["nothing to append to"]);
    missing.session_id = "s-missing".to_string();
    for (store, db) in stores.both() {
        assert_eq!(
            store.append_session_index_retrying(db, &missing, 3).await.expect("append"),
            SessionIndexAppendOutcome::Missing
        );
    }
    assert_same_index_reads(&stores, &ids).await;

    // A re-import removes an entry; another tenant's delete removes nothing.
    for (store, db) in stores.both() {
        let mut tx = db.begin_tenant_tx(TENANT).await.expect("tx");
        store
            .delete_session_index(tx.as_mut(), TENANT, "s-lantern")
            .await
            .expect("delete");
        store
            .delete_session_index(tx.as_mut(), TENANT, "s-other")
            .await
            .expect("delete");
        tx.commit().await.expect("commit");
    }
    assert_same_index_reads(&stores, &ids).await;
}

/// The SDS3 store's backlog reads `daemon.sqlite` a page at a time and stops
/// once it has enough: with more sessions and rowless recordings than a page
/// holds, and the backlog items deep in the order, every page size gives the
/// SDS8 statement's answer.
#[tokio::test]
async fn the_backlog_pages_across_more_recordings_than_one_batch() {
    let stores = open_stores().await;
    // 90 sessions, the 80 most recently started indexed and current, the 10
    // oldest missing or stale; then 40 rowless recordings, 30 indexed.
    for n in 0..90u32 {
        let id = format!("s-{n:03}");
        let started = format!(
            "2026-09-{:02}T{:02}:{:02}:00Z",
            1 + n / 24 % 28,
            n % 24,
            n % 60
        );
        add_session(&stores, TENANT, &id, &started, Some(i64::from(n % 5 + 1))).await;
    }
    for n in 0..40u32 {
        for db in [&stores.legacy_db, &stores.state_db] {
            add_recording(db, &format!("r-{n:03}"), i64::from(n % 3)).await;
        }
    }
    // Which sessions are oldest by start: order of the SDS8 statement.
    let mut conn = stores.legacy_db.pool().acquire().await.expect("conn");
    let all = stores
        .legacy
        .session_index_backlog_scoped(
            &mut conn,
            TENANT,
            true,
            SessionIndexBacklogScope::Missing,
            1000,
        )
        .await
        .expect("backlog");
    assert_eq!(all.len(), 130, "nothing is indexed yet");
    drop(conn);
    let indexed: Vec<String> = all
        .iter()
        .take(80)
        .chain(all.iter().skip(90).take(30))
        .map(|item| item.session_id.clone())
        .collect();
    for (store, db) in stores.both() {
        for (n, id) in indexed.iter().enumerate() {
            let item = all.iter().find(|item| &item.session_id == id).expect("listed");
            let mut d = doc(
                TENANT,
                id,
                "codex",
                &[(IndexedTurnKind::UserMessage, "indexed body")],
                0,
            );
            // Every tenth entry is stale: its recording is ahead of it.
            d.source_seq = if n % 10 == 9 {
                item.acknowledged_seq - 1
            } else {
                item.acknowledged_seq
            };
            let mut tx = db.begin_tenant_tx(TENANT).await.expect("tx");
            store.replace_session_index(tx.as_mut(), &d).await.expect("rebuild");
            tx.commit().await.expect("commit");
        }
    }
    let mut lc = stores.legacy_db.pool().acquire().await.expect("conn");
    let mut rc = stores.state_db.pool().acquire().await.expect("conn");
    for scope in [
        SessionIndexBacklogScope::MissingOrStale,
        SessionIndexBacklogScope::Missing,
    ] {
        for rowless in [false, true] {
            for limit in [1usize, 3, 12, 25, 500] {
                let expected = stores
                    .legacy
                    .session_index_backlog_scoped(&mut lc, TENANT, rowless, scope, limit)
                    .await
                    .expect("backlog");
                for page in [1usize, 4, 7, 32, 1000] {
                    assert_eq!(
                        stores
                            .sds3
                            .entry_backlog_paged(&mut rc, TENANT, rowless, scope, limit, page)
                            .await
                            .expect("backlog"),
                        expected,
                        "{scope:?} rowless={rowless} limit={limit} page={page}"
                    );
                }
                assert_eq!(
                    SessionIndexStore::session_index_backlog_scoped(
                        &stores.sds3,
                        &mut rc,
                        TENANT,
                        rowless,
                        scope,
                        limit
                    )
                    .await
                    .expect("backlog"),
                    expected
                );
            }
        }
    }
}
