// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the adapter tests: a real history store (the
//! row-encrypted store on a real SQLite file in a temporary directory, with
//! an invented key) and readers of what an adapter wrote.

#![allow(dead_code)]

use ah_domain_types::conversation::{ConversationTranscript, HISTORY_MODEL_SOURCES};
use ah_local_db::history::{EncryptedHistoryStore, HistoryFilter, HistoryStore as _};
use ah_local_db::{Database, EncryptedChatHistoryStore, PoolConfig, SymmetricKey};

/// A history store on a temporary SQLite file.
pub struct StoreFixture {
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
}

impl StoreFixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("daemon.sqlite");
        Self { _dir: dir, path }
    }

    /// Open (or reopen) the store, as a restarted daemon would.
    pub async fn open(&self) -> EncryptedHistoryStore {
        let db = Database::open_sqlite_path(&self.path, &PoolConfig::default())
            .await
            .expect("open the fixture database");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([0x3C; 32]),
        )
        .await
        .expect("open the history store");
        EncryptedHistoryStore::new(store)
    }
}

/// A filter of every source.
pub fn every_source() -> HistoryFilter {
    HistoryFilter::of_sources(HISTORY_MODEL_SOURCES)
}

/// A filter of one partition of every source.
pub fn partition(partition: &str) -> HistoryFilter {
    HistoryFilter {
        partition: Some(partition.to_string()),
        ..every_source()
    }
}

/// Every transcript `filter` admits, by platform conversation id.
pub async fn transcripts(
    store: &EncryptedHistoryStore,
    filter: &HistoryFilter,
) -> Vec<ConversationTranscript> {
    let conversations = store.conversations(filter, 1_000).await.expect("list");
    let mut out = Vec::new();
    for conversation in conversations {
        out.push(
            store
                .transcript(&conversation.id, filter)
                .await
                .expect("read")
                .expect("listed, so readable"),
        );
    }
    out.sort_by(|a, b| {
        a.conversation
            .platform_conversation_id
            .cmp(&b.conversation.platform_conversation_id)
    });
    out
}

/// The transcript whose platform conversation id is `id`.
pub fn find<'a>(transcripts: &'a [ConversationTranscript], id: &str) -> &'a ConversationTranscript {
    transcripts
        .iter()
        .find(|t| t.conversation.platform_conversation_id.as_deref() == Some(id))
        .unwrap_or_else(|| {
            panic!(
                "no conversation {id}; have {:?}",
                transcripts
                    .iter()
                    .map(|t| t.conversation.platform_conversation_id.clone())
                    .collect::<Vec<_>>()
            )
        })
}
