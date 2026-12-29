// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `ah chat-history sync` has sent to each hub, and what it selects to
//! send (HSS6; `specs/Hub-Synced-Session-Search.md` § "`ah chat-history
//! sync`", "What it sends" and "What has already been sent").
//!
//! The device keeps, per hub, which chats the hub has acknowledged and as of
//! which local write, in `chat_hub_acks` beside the sync-state tables in
//! `daemon.sqlite`:
//!
//! | Column           | Meaning                                                    |
//! | ---------------- | ---------------------------------------------------------- |
//! | `hub_url`        | the hub's base URL, normalized by the caller               |
//! | `org_id`         | the device store's tenant (tenant zero)                    |
//! | `owner_user_id`  | the device store's member (`''`)                           |
//! | `session_id`     | the chat's session id                                      |
//! | `acked_write_at` | the chat's `last_synced_at` when the hub acknowledged it   |
//! | `acked_decision` | the hub's decision: `inserted`, `updated` or a skip reason |
//!
//! A chat is sent when it has no row for the hub or its `last_synced_at`
//! differs from `acked_write_at` ([`needs_send`]). A row is written only from
//! a hub's answer, after the batch it belongs to returns
//! ([`HubAcks::record`]), and an `account-conflict` skip is never one
//! ([`ack_decision`]), so it is reported again on every run until it is
//! resolved.
//!
//! The table is a device's: migration `20261218120000_chat_hub_acks` creates
//! it in a SQLite `daemon.sqlite` (its PostgreSQL twin changes nothing), and
//! a PostgreSQL store refuses it (`crate::history::ChatSyncState::hub_acks`).
//! The store's open does not create it (decided 2026-12-18).

use std::collections::HashMap;

use sqlx::{AnyConnection, AnyPool, Row as _};

use super::bundle::{BundleExportFilter, ImportAction, SkipReason, bundle_selects};
use super::sync::ImmediateTx;
use super::{BundleError, ChatHistoryError, ChatHistoryResult, HistoryScope, parse_chat_timestamp};

/// One chat the sync may send: a human chat session export selects, or a
/// browser-automation chat (`agent_ask`) with a provider conversation id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubSyncCandidate {
    /// The chat's session id.
    pub session_id: String,
    /// Its local write time (`last_synced_at`), `None` for a row written
    /// before the column was.
    pub last_synced_at: Option<String>,
}

/// The chats of the `chat_sessions` table of `pool` the sync selects under
/// `filter`, in id order: the human chat sessions export selects
/// (`crate::chat_history::bundle::bundle_session_ids_in`) and the
/// browser-automation chats (`origin_kind = 'agent_ask'`) that carry a
/// provider conversation id, narrowed by the filter's providers and profile
/// as export narrows them. Coding sessions never. Both device stores keep
/// these columns (the SDS8 `daemon.sqlite` and the SDS3 `history.sqlite`).
///
/// # Errors
///
/// [`BundleError::Store`] when the table cannot be read.
pub(crate) async fn hub_sync_candidates_in(
    pool: &AnyPool,
    filter: &BundleExportFilter,
) -> Result<Vec<HubSyncCandidate>, BundleError> {
    let rows = sqlx::query(
        "SELECT session_id, provider, profile_name, account_email, updated_at, last_synced_at \
         FROM chat_sessions \
         WHERE session_kind = 'chat' AND provider <> 'coding' \
           AND (origin_kind = 'human' \
                OR (origin_kind = 'agent_ask' AND provider_conversation_id IS NOT NULL \
                    AND provider_conversation_id <> '')) \
         ORDER BY session_id",
    )
    .fetch_all(pool)
    .await
    .map_err(ChatHistoryError::from)?;
    let mut candidates = Vec::new();
    for row in &rows {
        let session_id: String = row.try_get("session_id").map_err(ChatHistoryError::from)?;
        let provider: String = row.try_get("provider").map_err(ChatHistoryError::from)?;
        let profile_name: String = row.try_get("profile_name").map_err(ChatHistoryError::from)?;
        let account_email: Option<String> =
            row.try_get("account_email").map_err(ChatHistoryError::from)?;
        let updated_at: String = row.try_get("updated_at").map_err(ChatHistoryError::from)?;
        let last_synced_at: Option<String> =
            row.try_get("last_synced_at").map_err(ChatHistoryError::from)?;
        if bundle_selects(
            filter,
            &provider,
            &profile_name,
            account_email.as_deref(),
            &updated_at,
        ) {
            candidates.push(HubSyncCandidate {
                session_id,
                last_synced_at,
            });
        }
    }
    Ok(candidates)
}

/// Whether the sync sends a chat whose local write time is `last_synced_at`
/// when the hub acknowledged it as of `acked_write_at` (`None`: no row for
/// the hub). `all` (`--all`) sends every selected chat.
///
/// A chat is sent when it has no row, or when its write time differs from
/// the acknowledged one, earlier or later: `last_synced_at` is wall-clock
/// time, which steps back on an NTP correction or a VM resume, so a later
/// write can carry an earlier stamp. A resend is harmless, since the hub's
/// import rules decide each entry it receives. Two times that parse are
/// compared as instants (one instant written in two offsets is one time);
/// otherwise as text, so a row written before `last_synced_at` was,
/// acknowledged as `''`, is not resent, and an acknowledgement whose time
/// does not parse differs from any write time that does.
pub fn needs_send(last_synced_at: Option<&str>, acked_write_at: Option<&str>, all: bool) -> bool {
    if all {
        return true;
    }
    let Some(acked) = acked_write_at else {
        return true;
    };
    let last = last_synced_at.unwrap_or("");
    match (parse_chat_timestamp(last), parse_chat_timestamp(acked)) {
        (Some(last_at), Some(acked_at)) => last_at != acked_at,
        _ => last != acked,
    }
}

/// The decision a hub's answer for one chat is acknowledged with
/// (`acked_decision`): `inserted`, `updated`, or the skip reason. `None`
/// for an `account-conflict` skip, which is never acknowledged: the chat is
/// sent, and reported, again on every run until the conflict is resolved.
pub fn ack_decision(action: ImportAction) -> Option<&'static str> {
    match action {
        ImportAction::Inserted => Some("inserted"),
        ImportAction::Updated => Some("updated"),
        ImportAction::Skipped(SkipReason::AccountConflict) => None,
        ImportAction::Skipped(reason) => Some(reason.as_str()),
    }
}

/// One acknowledgement to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubAck {
    /// The chat's session id.
    pub session_id: String,
    /// Its `last_synced_at` as read when the chats were listed at the start
    /// of the run (`''` when the row has none).
    pub acked_write_at: String,
    /// [`ack_decision`] of the hub's answer.
    pub acked_decision: String,
}

/// The hub acknowledgements of one store's tenant and member in
/// `daemon.sqlite` (`crate::history::ChatSyncState::hub_acks`).
#[derive(Clone, Copy)]
pub struct HubAcks<'a> {
    pool: &'a AnyPool,
    scope: &'a HistoryScope,
}

impl<'a> HubAcks<'a> {
    /// The acknowledgements of `scope` in the SQLite database `pool`.
    pub(crate) fn new(pool: &'a AnyPool, scope: &'a HistoryScope) -> Self {
        Self { pool, scope }
    }

    /// Every chat the hub `hub_url` (normalized) has acknowledged, by
    /// session id, with its `acked_write_at`.
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn acked_write_times(
        &self,
        hub_url: &str,
    ) -> ChatHistoryResult<HashMap<String, String>> {
        let rows = sqlx::query(
            "SELECT session_id, acked_write_at FROM chat_hub_acks \
             WHERE hub_url = ? AND org_id = ? AND owner_user_id = ?",
        )
        .bind(hub_url)
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .fetch_all(self.pool)
        .await?;
        let mut acked = HashMap::with_capacity(rows.len());
        for row in &rows {
            acked.insert(
                row.try_get::<String, _>("session_id")?,
                row.try_get::<String, _>("acked_write_at")?,
            );
        }
        Ok(acked)
    }

    /// Every acknowledgement of the hub `hub_url`, in session id order: the
    /// session id, `acked_write_at` and `acked_decision` (for reports and
    /// tests).
    ///
    /// # Errors
    ///
    /// The database error.
    pub async fn list(&self, hub_url: &str) -> ChatHistoryResult<Vec<HubAck>> {
        let rows = sqlx::query(
            "SELECT session_id, acked_write_at, acked_decision FROM chat_hub_acks \
             WHERE hub_url = ? AND org_id = ? AND owner_user_id = ? ORDER BY session_id",
        )
        .bind(hub_url)
        .bind(self.scope.org_id())
        .bind(self.scope.owner_user_id())
        .fetch_all(self.pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(HubAck {
                    session_id: row.try_get("session_id")?,
                    acked_write_at: row.try_get("acked_write_at")?,
                    acked_decision: row.try_get("acked_decision")?,
                })
            })
            .collect()
    }

    /// Record `acks` for the hub `hub_url` (normalized), in one write
    /// transaction: each replaces the chat's earlier acknowledgement of that
    /// hub. Called with what the hub answered for one batch, after it
    /// returned.
    ///
    /// # Errors
    ///
    /// The database error; nothing is recorded then.
    pub async fn record(&self, hub_url: &str, acks: &[HubAck]) -> ChatHistoryResult<()> {
        if acks.is_empty() {
            return Ok(());
        }
        let mut tx = ImmediateTx::begin(self.pool).await?;
        let result = record_in(tx.conn(), self.scope, hub_url, acks).await;
        tx.finish(result).await
    }
}

async fn record_in(
    conn: &mut AnyConnection,
    scope: &HistoryScope,
    hub_url: &str,
    acks: &[HubAck],
) -> ChatHistoryResult<()> {
    for ack in acks {
        sqlx::query(
            "INSERT INTO chat_hub_acks \
                 (hub_url, org_id, owner_user_id, session_id, acked_write_at, acked_decision) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (hub_url, org_id, owner_user_id, session_id) DO UPDATE SET \
                 acked_write_at = excluded.acked_write_at, \
                 acked_decision = excluded.acked_decision",
        )
        .bind(hub_url)
        .bind(scope.org_id())
        .bind(scope.owner_user_id())
        .bind(&ack.session_id)
        .bind(&ack.acked_write_at)
        .bind(&ack.acked_decision)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: &str = "2026-12-01T10:00:00.000Z";
    const T2: &str = "2026-12-01T10:00:00.001Z";

    #[test]
    fn a_chat_without_an_acknowledgement_is_sent() {
        assert!(needs_send(Some(T1), None, false));
        assert!(needs_send(None, None, false));
    }

    #[test]
    fn a_chat_acknowledged_as_of_its_write_is_not_sent() {
        // Equal: the hub has this write.
        assert!(!needs_send(Some(T1), Some(T1), false));
        // The same instant written in another offset is the same time.
        assert!(!needs_send(
            Some("2026-12-01T11:00:00.000+01:00"),
            Some(T1),
            false
        ));
    }

    #[test]
    fn a_chat_written_after_its_acknowledgement_is_sent() {
        assert!(needs_send(Some(T2), Some(T1), false));
    }

    /// A write stamped earlier than its acknowledgement (the wall clock
    /// stepped back: an NTP correction, a VM resume) is a write the hub may
    /// not have, so it is sent (_Decided 2026-12-21_).
    #[test]
    fn a_chat_whose_write_time_is_earlier_than_its_acknowledgement_is_sent() {
        assert!(needs_send(Some(T1), Some(T2), false));
        assert!(needs_send(
            Some("2026-11-30T23:59:59.999Z"),
            Some(T1),
            false
        ));
    }

    #[test]
    fn all_sends_every_chat() {
        assert!(needs_send(Some(T1), Some(T1), true));
        assert!(needs_send(Some(T1), Some(T2), true));
        assert!(needs_send(None, Some(""), true));
    }

    #[test]
    fn unparsable_times() {
        // A row with no write time, acknowledged as '', is not resent.
        assert!(!needs_send(None, Some(""), false));
        // An unreadable acknowledgement differs from any readable write.
        assert!(needs_send(Some(T1), Some("garbage"), false));
        // An unreadable write time is resent only when it changed.
        assert!(needs_send(Some("garbage-2"), Some("garbage"), false));
        assert!(!needs_send(Some("garbage"), Some("garbage"), false));
    }

    #[test]
    fn an_account_conflict_is_not_acknowledged() {
        assert_eq!(ack_decision(ImportAction::Inserted), Some("inserted"));
        assert_eq!(ack_decision(ImportAction::Updated), Some("updated"));
        assert_eq!(
            ack_decision(ImportAction::Skipped(SkipReason::Unchanged)),
            Some("unchanged")
        );
        assert_eq!(
            ack_decision(ImportAction::Skipped(SkipReason::Older)),
            Some("older")
        );
        assert_eq!(
            ack_decision(ImportAction::Skipped(SkipReason::KeptCaptured)),
            Some("kept-captured")
        );
        assert_eq!(
            ack_decision(ImportAction::Skipped(SkipReason::AccountConflict)),
            None
        );
    }

    /// The acknowledgements round-trip through a real `daemon.sqlite`
    /// schema (migration `20261218120000_chat_hub_acks` creates the table),
    /// are scoped to the hub, and a later record replaces a chat's earlier
    /// one.
    #[tokio::test]
    async fn acknowledgements_are_recorded_per_hub_and_replaced() {
        let db = crate::Database::open_in_memory().await.expect("database");
        // The migrated database has the table before any store opens on it.
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'chat_hub_acks'",
        )
        .fetch_all(db.pool())
        .await
        .expect("read the schema");
        assert_eq!(
            tables,
            ["chat_hub_acks"],
            "the migration creates chat_hub_acks"
        );
        let store = super::super::EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            super::super::SymmetricKey::from_bytes([0x21; 32]),
        )
        .await
        .expect("store");
        let acks = HubAcks::new(store.pool(), store.scope());
        let hub_a = "https://hub-a.example.test";
        let hub_b = "https://hub-b.example.test:8443";
        let ack = |id: &str, at: &str, decision: &str| HubAck {
            session_id: id.to_string(),
            acked_write_at: at.to_string(),
            acked_decision: decision.to_string(),
        };
        acks.record(
            hub_a,
            &[ack("s1", T1, "inserted"), ack("s2", T1, "unchanged")],
        )
        .await
        .expect("record a");
        acks.record(hub_b, &[ack("s1", T1, "older")]).await.expect("record b");
        acks.record(hub_a, &[ack("s1", T2, "updated")]).await.expect("replace");
        acks.record(hub_a, &[]).await.expect("nothing to record");

        assert_eq!(
            acks.list(hub_a).await.expect("list a"),
            vec![ack("s1", T2, "updated"), ack("s2", T1, "unchanged")]
        );
        assert_eq!(
            acks.list(hub_b).await.expect("list b"),
            vec![ack("s1", T1, "older")]
        );
        let times = acks.acked_write_times(hub_a).await.expect("times");
        assert_eq!(times.get("s1").map(String::as_str), Some(T2));
        assert_eq!(times.get("s2").map(String::as_str), Some(T1));
        assert!(
            acks.acked_write_times("https://other.example.test")
                .await
                .expect("other hub")
                .is_empty()
        );
    }
}
