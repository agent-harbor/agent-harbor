// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two-file commit order of the SDS3 store (`commit_both`), with a crash
//! between the two commits injected through the test seam
//! (`CRASH_AFTER_FIRST_COMMIT`): the duplicate merge, which removes a
//! record, must leave the loser beside its winner; an insert-only write
//! leaves the record ahead of the sync state, which the seeding repairs
//! (`specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of
//! the history database (SDS2, SDS3)", "Every write to both files";
//! `specs/Chat-History-Sync-State.md` §6.3).
//!
//! No mocks: real SQLite files in a temporary directory, `history.sqlite`
//! keyed with SQLCipher. Every identity and account is an invented fixture.

use std::cell::Cell;
use std::collections::BTreeMap;

use super::*;
use crate::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatOrigin, ChatRole, ChatSessionAccount, ChatSurface,
    ChatTurn, SymmetricKey,
};
use crate::history::{ChatSessionStore, history_database_key};
use crate::{Database, PoolConfig};

const MASTER_KEY: [u8; 32] = [0x6B; 32];
/// An invented ChatGPT account (the provider's `user-…` id shape).
const ACCOUNT_KEY: &str = "id:user-FixtureMergeAccount00001";
const WINNER: &str = "chat-gpt-merge-winner";
const LOSER: &str = "chat-gpt-merge-loser";
/// An id an earlier merge folded into the loser.
const OLDER: &str = "chat-gpt-merged-earlier";

/// A `daemon.sqlite` holding the sync state and a `history.sqlite` holding
/// the records, in one temporary directory.
struct Files {
    dir: tempfile::TempDir,
    state_db: Database,
}

impl Files {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let state_db =
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("open daemon.sqlite");
        Self { dir, state_db }
    }

    fn state(&self) -> &sqlx::AnyPool {
        self.state_db.pool()
    }

    /// `history.sqlite` without its sync state (no open-time steps).
    async fn records_only(&self) -> Fts5HistoryStore {
        Fts5HistoryStore::open(
            &self.dir.path().join("history.sqlite"),
            history_database_key(&SymmetricKey::from_bytes(MASTER_KEY)),
        )
        .await
        .expect("open history.sqlite")
    }

    /// Open the store as the daemon does: attaching the sync state runs the
    /// open-time merge, seeding and repair.
    async fn open(&self) -> ChatHistoryResult<Fts5HistoryStore> {
        let sync = EncryptedChatHistoryStore::open_with_master_key(
            self.state().clone(),
            SymmetricKey::from_bytes(MASTER_KEY),
        )
        .await
        .expect("open the sync state");
        self.records_only().await.with_sync_state(sync).await
    }

    /// [`Self::open`] with a crash injected after the first of its two
    /// commits.
    async fn open_crashing(&self) -> ChatHistoryResult<Fts5HistoryStore> {
        CRASH_AFTER_FIRST_COMMIT.scope(Cell::new(true), self.open()).await
    }

    /// The session ids `history.sqlite` holds.
    async fn record_ids(&self) -> Vec<String> {
        sqlx::query("SELECT session_id FROM chat_sessions ORDER BY session_id")
            .fetch_all(self.records_only().await.pool())
            .await
            .expect("records")
            .iter()
            .map(|row| row.get::<String, _>("session_id"))
            .collect()
    }

    /// The session ids the sync state names: the sync rows' links and the
    /// aliases' targets.
    async fn named_by_sync_state(&self) -> Vec<(&'static str, String)> {
        let mut named = Vec::new();
        for (what, sql) in [
            (
                "sync row",
                "SELECT session_id FROM chat_sync_conversations WHERE session_id IS NOT NULL",
            ),
            ("alias", "SELECT session_id FROM chat_session_aliases"),
        ] {
            for row in sqlx::query(sql).fetch_all(self.state()).await.expect(what) {
                named.push((what, row.get::<String, _>("session_id")));
            }
        }
        named
    }

    /// The invariant a crash between the two commits must keep: no sync row
    /// and no alias names a session `history.sqlite` lacks.
    async fn assert_sync_state_names_only_records(&self, when: &str) {
        let records = self.record_ids().await;
        let dangling: Vec<_> = self
            .named_by_sync_state()
            .await
            .into_iter()
            .filter(|(_, id)| !records.contains(id))
            .collect();
        assert!(
            dangling.is_empty(),
            "{when}: the sync state names sessions history.sqlite lacks: {dangling:?} \
             (records: {records:?})"
        );
    }

    /// The alias pairs `(old id, target)`.
    async fn aliases(&self) -> Vec<(String, String)> {
        sqlx::query(
            "SELECT old_session_id, session_id FROM chat_session_aliases ORDER BY old_session_id",
        )
        .fetch_all(self.state())
        .await
        .expect("aliases")
        .iter()
        .map(|row| (row.get("old_session_id"), row.get("session_id")))
        .collect()
    }

    /// The sessions the sync rows link.
    async fn linked(&self) -> Vec<String> {
        sqlx::query(
            "SELECT session_id FROM chat_sync_conversations WHERE session_id IS NOT NULL \
             ORDER BY session_id",
        )
        .fetch_all(self.state())
        .await
        .expect("sync rows")
        .iter()
        .map(|row| row.get("session_id"))
        .collect()
    }
}

/// A backfilled ChatGPT chat of `account_key`, updated on `day`.
fn keyed_chat(
    session_id: &str,
    conversation: &str,
    account_key: &str,
    label: &str,
    day: u32,
) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("account_email".to_string(), label.to_string());
    UpsertChatSessionRequest {
        session_id: session_id.to_string(),
        provider: "chatgpt".to_string(),
        profile_name: "default".to_string(),
        provider_conversation_id: Some(conversation.to_string()),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: format!("2026-10-{day:02}T08:00:00Z"),
        updated_at: format!("2026-10-{day:02}T09:30:00.250+00:00"),
        payload: ChatConversationPayload {
            title: format!("Fixture conversation {conversation}"),
            provider_url: Some(format!("https://example.invalid/c/{conversation}")),
            model: Some("fixture-model".to_string()),
            turns: vec![ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: format!("a fixture question in {conversation}"),
                created_at: Some(format!("2026-10-{day:02}T09:00:00+00:00")),
                model: None,
                citations: Vec::new(),
            }],
            extra_metadata,
        },
        source: None,
        account: Some(ChatSessionAccount {
            account_key: account_key.to_string(),
            label: Some(label.to_string()),
        }),
    }
}

/// Two sessions of one conversation under one account, as an older release
/// left them: the loser (older) holds the conversation's sync row, the
/// winner (newer) none, and an earlier merge's alias names the loser. The
/// open-time merge must re-point the sync row and the alias to the winner
/// and delete the loser. With a crash after the first of its two commits,
/// the sync state must still name only sessions `history.sqlite` holds (the
/// loser stays beside its winner), and the next open completes the merge.
#[tokio::test]
async fn a_crash_between_the_merge_commits_leaves_the_loser_beside_its_winner() {
    let files = Files::new().await;
    let store = files.open().await.expect("open");
    let label = "fixture.merge@example.invalid";
    store
        .upsert_session(&keyed_chat(WINNER, "c-merge-1", ACCOUNT_KEY, label, 5))
        .await
        .expect("write the winner");
    store
        .upsert_session(&keyed_chat(LOSER, "c-merge-2", ACCOUNT_KEY, label, 3))
        .await
        .expect("write the loser");
    drop(store);
    // The loser names the winner's conversation; only the loser keeps a sync
    // row, so the merge re-points it rather than deleting it.
    sqlx::query(
        "UPDATE chat_sessions SET provider_conversation_id = 'c-merge-1' WHERE session_id = ?",
    )
    .bind(LOSER)
    .execute(files.records_only().await.pool())
    .await
    .expect("make a duplicate");
    sqlx::query("DELETE FROM chat_sync_conversations WHERE session_id = ?")
        .bind(WINNER)
        .execute(files.state())
        .await
        .expect("leave the loser the only sync row");
    sqlx::query(
        "INSERT INTO chat_session_aliases (old_session_id, session_id, merged_at) \
         VALUES (?, ?, '2026-10-20T00:00:00.000Z')",
    )
    .bind(OLDER)
    .bind(LOSER)
    .execute(files.state())
    .await
    .expect("an earlier merge's alias");
    files.assert_sync_state_names_only_records("before the merge").await;
    assert_eq!(files.linked().await, vec![LOSER.to_string()]);

    // The open-time merge, crashing between its two commits.
    let crashed = files.open_crashing().await;
    assert!(crashed.is_err(), "the injected crash fails the open");
    files.assert_sync_state_names_only_records("after the crash").await;
    assert!(
        files.record_ids().await.contains(&WINNER.to_string()),
        "the winner is never removed"
    );

    // The next open merges again and completes the merge.
    let reopened = files.open().await.expect("reopen");
    assert_eq!(
        reopened.open_report().rows_removed(),
        1,
        "the next open merges the loser: {:?}",
        reopened.open_report()
    );
    assert_eq!(files.record_ids().await, vec![WINNER.to_string()]);
    assert_eq!(files.linked().await, vec![WINNER.to_string()]);
    assert_eq!(
        files.aliases().await,
        vec![
            (LOSER.to_string(), WINNER.to_string()),
            (OLDER.to_string(), WINNER.to_string()),
        ]
    );
    files.assert_sync_state_names_only_records("after the second open").await;
    let resolved = reopened.get_session(LOSER).await.expect("get").expect("resolved");
    assert_eq!(
        resolved.session_id, WINNER,
        "the loser's id reads the winner"
    );
    let resolved = reopened.get_session(OLDER).await.expect("get").expect("resolved");
    assert_eq!(
        resolved.session_id, WINNER,
        "the earlier alias reads the winner"
    );
    drop(reopened);
    // A third open finds nothing more to merge.
    let again = files.open().await.expect("open again");
    assert_eq!(again.open_report().rows_removed(), 0);
}

/// Control: an insert-only write (a new account's first session) with the
/// same crash after its first commit leaves the record ahead of the sync
/// state (no account row, no sync row), which never names a missing
/// session; the next open's repair and seeding restore both.
#[tokio::test]
async fn a_crash_between_the_merge_commits_control_an_insert_is_repaired_by_the_seeding() {
    let files = Files::new().await;
    let store = files.open().await.expect("open");
    let fresh = keyed_chat(
        "chat-gpt-insert-only",
        "c-insert-1",
        ACCOUNT_KEY,
        "fixture.insert@example.invalid",
        7,
    );
    let crashed = CRASH_AFTER_FIRST_COMMIT
        .scope(Cell::new(true), store.upsert_session(&fresh))
        .await;
    assert!(crashed.is_err(), "the injected crash fails the write");
    drop(store);
    assert_eq!(
        files.record_ids().await,
        vec!["chat-gpt-insert-only".to_string()],
        "history.sqlite committed first"
    );
    assert!(files.linked().await.is_empty(), "the sync row was lost");
    files.assert_sync_state_names_only_records("after the crash").await;

    let reopened = files.open().await.expect("reopen");
    assert_eq!(
        reopened.open_report().seeded,
        1,
        "the seeding links the session"
    );
    assert_eq!(
        reopened.repair_report(),
        &OpenRepairReport {
            accounts_restored: 1,
            labels_restored: 0,
        }
    );
    assert_eq!(
        files.linked().await,
        vec!["chat-gpt-insert-only".to_string()]
    );
    files.assert_sync_state_names_only_records("after the reopen").await;
}
