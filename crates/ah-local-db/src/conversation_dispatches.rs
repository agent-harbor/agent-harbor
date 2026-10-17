// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Conversation dispatches (`specs/External-Conversation-Routing.md`
//! § "Conversation dispatch"; campaign milestone WA5; migration
//! `20261017000100_conversation_dispatch_and_binding_budgets`).
//!
//! One row per inbound conversation message that was dispatched onto task
//! creation. The row is the durable state the dispatch survives a restart
//! with:
//!
//! ```text
//! launching ──► running ──► ready ─────────────► delivered
//!     │                 └─► draft ──► approved ─► delivered
//!     │                           └─► rejected
//!     └──► refused ─────────────────────────────► delivered
//! ```
//!
//! A conversation is a chat as one channel sees it: `channel_id` is the
//! `channels` row of the bot that received the message (or, for a
//! registration without a row, its channel type). Two bots of one
//! organization may sit in the same chat, and each answers only its own
//! dispatches, through itself.
//!
//! `seq` orders a conversation's dispatches: a reply is delivered only when
//! every earlier dispatch of the conversation is settled (`delivered` or
//! `rejected`), so output ordering holds whatever order tasks finish in, and
//! across a restart. Delivery records the outbound receipt
//! (`outbound_message_id`, `delivered_at`) exactly once: the transition to
//! `delivered` is conditional on the state it leaves.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]): on hosted
//! PostgreSQL the table is under forced row-level security keyed by `org_id`.

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// The approval policies a dispatch may carry.
pub const APPROVALS: &[&str] = &["autonomous", "draft"];

/// One stored dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredDispatch {
    /// `cdp_…`.
    pub dispatch_id: String,
    /// The channel that received the message (see the module docs).
    pub channel_id: String,
    /// The network.
    pub channel_type: String,
    /// The conversation on the network.
    pub conversation_id: String,
    /// The dispatch's position in its conversation.
    pub seq: i64,
    /// The inbound message's identity on the network.
    pub message_key: String,
    /// The `channel_messages` row of the inbound message.
    pub inbound_message_id: Option<i64>,
    /// The text the task is launched with.
    pub prompt: String,
    /// One of [`APPROVALS`].
    pub approval: String,
    /// Its state (see the module docs).
    pub state: String,
    /// The task the message created.
    pub task_id: Option<String>,
    /// The reply to deliver.
    pub reply: Option<String>,
    /// Why admission refused the task.
    pub refusal: Option<String>,
    /// Who decided a draft.
    pub decided_by: Option<String>,
    /// When a draft was decided.
    pub decided_at: Option<String>,
    /// The receipt: the `channel_messages` row of the delivered reply.
    pub outbound_message_id: Option<i64>,
    /// When the reply was delivered.
    pub delivered_at: Option<String>,
    /// When it was dispatched.
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
}

/// A dispatch to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDispatch<'a> {
    /// The channel that received the message (see the module docs).
    pub channel_id: &'a str,
    /// The network.
    pub channel_type: &'a str,
    /// The conversation.
    pub conversation_id: &'a str,
    /// The inbound message's identity on the network.
    pub message_key: &'a str,
    /// The `channel_messages` row of the inbound message.
    pub inbound_message_id: Option<i64>,
    /// The text the task is launched with.
    pub prompt: &'a str,
    /// One of [`APPROVALS`].
    pub approval: &'a str,
}

/// The conversation dispatches of one organization.
pub struct ConversationDispatches;

const COLUMNS: &str = "dispatch_id, channel_id, channel_type, conversation_id, seq, message_key, \
     inbound_message_id, prompt, approval, state, task_id, reply, refusal, decided_by, \
     decided_at, outbound_message_id, delivered_at, created_at, updated_at";

impl ConversationDispatches {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<StoredDispatch> {
        Ok(StoredDispatch {
            dispatch_id: row.try_get("dispatch_id")?,
            channel_id: row.try_get("channel_id")?,
            channel_type: row.try_get("channel_type")?,
            conversation_id: row.try_get("conversation_id")?,
            seq: row.try_get("seq")?,
            message_key: row.try_get("message_key")?,
            inbound_message_id: row.try_get("inbound_message_id")?,
            prompt: row.try_get("prompt")?,
            approval: row.try_get("approval")?,
            state: row.try_get("state")?,
            task_id: row.try_get("task_id")?,
            reply: row.try_get("reply")?,
            refusal: row.try_get("refusal")?,
            decided_by: row.try_get("decided_by")?,
            decided_at: row.try_get("decided_at")?,
            outbound_message_id: row.try_get("outbound_message_id")?,
            delivered_at: row.try_get("delivered_at")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// The dispatch `dispatch_id`.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        dispatch_id: &str,
    ) -> crate::Result<Option<StoredDispatch>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM conversation_dispatches WHERE org_id = ? AND dispatch_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(dispatch_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The dispatch of an inbound message, by its identity on the network as
    /// the channel `channel_id` received it.
    pub async fn by_message(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        channel_id: &str,
        conversation_id: &str,
        message_key: &str,
    ) -> crate::Result<Option<StoredDispatch>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM conversation_dispatches WHERE org_id = ? AND \
                 channel_id = ? AND conversation_id = ? AND message_key = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(channel_id)
            .bind(conversation_id)
            .bind(message_key)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Record a dispatch for an inbound message, after every earlier one of
    /// its conversation, unless the message was dispatched already (a
    /// redelivered webhook, a re-polled update): that dispatch is returned,
    /// with `false`.
    pub async fn record(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        new: &NewDispatch<'_>,
    ) -> crate::Result<(StoredDispatch, bool)> {
        if !APPROVALS.contains(&new.approval) {
            return Err(crate::Error::generic(format!(
                "{} is not a dispatch approval policy",
                new.approval
            )));
        }
        if let Some(existing) = Self::by_message(
            conn,
            org_id,
            new.channel_id,
            new.conversation_id,
            new.message_key,
        )
        .await?
        {
            return Ok((existing, false));
        }
        let next_sql = portable_conn(
            conn,
            "SELECT COALESCE(MAX(seq), 0) + 1 AS next FROM conversation_dispatches \
             WHERE org_id = ? AND channel_id = ? AND conversation_id = ?",
        );
        let next: i64 = sqlx::query(&next_sql)
            .bind(org_id)
            .bind(new.channel_id)
            .bind(new.conversation_id)
            .fetch_one(&mut *conn)
            .await?
            .try_get("next")?;
        let now = db_now_conn(conn).await?;
        let dispatch_id = format!("cdp_{}", uuid::Uuid::new_v4().simple());
        let sql = portable_conn(
            conn,
            "INSERT INTO conversation_dispatches \
               (org_id, dispatch_id, channel_id, channel_type, conversation_id, seq, \
                message_key, inbound_message_id, prompt, approval, state, created_at, \
                updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'launching', ?, ?)",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(&dispatch_id)
            .bind(new.channel_id)
            .bind(new.channel_type)
            .bind(new.conversation_id)
            .bind(next)
            .bind(new.message_key)
            .bind(new.inbound_message_id)
            .bind(new.prompt)
            .bind(new.approval)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        let stored = Self::get(conn, org_id, &dispatch_id)
            .await?
            .ok_or_else(|| crate::Error::generic("a recorded dispatch is not readable"))?;
        Ok((stored, true))
    }

    /// Move a dispatch from one of `from` to `to`, setting `columns`
    /// (`column = ?` assignments bound in order to `values`). Whether it
    /// moved: a dispatch already past `from` is left as it is.
    async fn transition(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        dispatch_id: &str,
        from: &[&str],
        to: &str,
        assignments: &[(&str, Option<String>)],
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let mut set = String::from("state = ?, updated_at = ?");
        for (column, _) in assignments {
            set.push_str(&format!(", {column} = ?"));
        }
        let placeholders = vec!["?"; from.len()].join(", ");
        let sql = portable_conn(
            conn,
            &format!(
                "UPDATE conversation_dispatches SET {set} WHERE org_id = ? AND dispatch_id = ? \
                 AND state IN ({placeholders})"
            ),
        );
        let mut query = sqlx::query(&sql).bind(to.to_string()).bind(now);
        for (_, value) in assignments {
            query = query.bind(value.clone());
        }
        query = query.bind(org_id.to_string()).bind(dispatch_id.to_string());
        for state in from {
            query = query.bind((*state).to_string());
        }
        Ok(query.execute(&mut *conn).await?.rows_affected() == 1)
    }

    /// The task was created: `launching` → `running`.
    pub async fn set_running(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        dispatch_id: &str,
        task_id: &str,
    ) -> crate::Result<bool> {
        Self::transition(
            conn,
            org_id,
            dispatch_id,
            &["launching"],
            "running",
            &[("task_id", Some(task_id.to_string()))],
        )
        .await
    }

    /// Admission refused the task: `launching` → `refused`, the refusal
    /// becoming the reply.
    pub async fn set_refused(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        dispatch_id: &str,
        refusal: &str,
        reply: &str,
    ) -> crate::Result<bool> {
        Self::transition(
            conn,
            org_id,
            dispatch_id,
            &["launching"],
            "refused",
            &[
                ("refusal", Some(refusal.to_string())),
                ("reply", Some(reply.to_string())),
            ],
        )
        .await
    }

    /// The task finished: `running` → `ready` (autonomous) or `draft`.
    pub async fn set_finished(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        dispatch: &StoredDispatch,
        reply: &str,
    ) -> crate::Result<bool> {
        let to = if dispatch.approval == "draft" {
            "draft"
        } else {
            "ready"
        };
        Self::transition(
            conn,
            org_id,
            &dispatch.dispatch_id,
            &["running"],
            to,
            &[("reply", Some(reply.to_string()))],
        )
        .await
    }

    /// Decide a draft: `draft` → `approved` or `rejected`. Whether it was a
    /// draft.
    pub async fn decide(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        dispatch_id: &str,
        approve: bool,
        decided_by: Option<&str>,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        Self::transition(
            conn,
            org_id,
            dispatch_id,
            &["draft"],
            if approve { "approved" } else { "rejected" },
            &[
                ("decided_by", decided_by.map(str::to_string)),
                ("decided_at", Some(now)),
            ],
        )
        .await
    }

    /// The reply was delivered: `ready`, `approved` or `refused` →
    /// `delivered`, with its receipt. Whether this call recorded it (a second
    /// delivery of the same dispatch finds it delivered already).
    pub async fn set_delivered(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        dispatch_id: &str,
        outbound_message_id: Option<i64>,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE conversation_dispatches SET state = 'delivered', outbound_message_id = ?, \
               delivered_at = ?, updated_at = ? \
             WHERE org_id = ? AND dispatch_id = ? AND state IN ('ready', 'approved', 'refused')",
        );
        Ok(sqlx::query(&sql)
            .bind(outbound_message_id)
            .bind(&now)
            .bind(&now)
            .bind(org_id)
            .bind(dispatch_id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            == 1)
    }

    /// Every dispatch not yet settled (neither `delivered` nor `rejected`)
    /// received by the channels `channel_ids`, by conversation and position.
    pub async fn unsettled(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        channel_ids: &[String],
    ) -> crate::Result<Vec<StoredDispatch>> {
        if channel_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; channel_ids.len()].join(", ");
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM conversation_dispatches WHERE org_id = ? AND \
                 channel_id IN ({placeholders}) AND state NOT IN ('delivered', 'rejected') \
                 ORDER BY channel_id, conversation_id, seq"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for channel in channel_ids {
            query = query.bind(channel.as_str());
        }
        let rows = query.fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// The organization's dispatches, optionally in one state, oldest first.
    pub async fn list(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        state: Option<&str>,
        limit: i64,
    ) -> crate::Result<Vec<StoredDispatch>> {
        let filter = if state.is_some() {
            " AND state = ?"
        } else {
            ""
        };
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM conversation_dispatches WHERE org_id = ?{filter} \
                 ORDER BY created_at, channel_id, conversation_id, seq LIMIT ?"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(state) = state {
            query = query.bind(state);
        }
        let rows = query.bind(limit).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    const ORG: &str = "00000000-0000-0000-0000-000000000000";

    fn message<'a>(key: &'a str, approval: &'a str) -> NewDispatch<'a> {
        NewDispatch {
            channel_id: "chan-1",
            channel_type: "telegram",
            conversation_id: "42",
            message_key: key,
            inbound_message_id: Some(7),
            prompt: "hello",
            approval,
        }
    }

    /// A conversation's dispatches take consecutive positions, and a message
    /// recorded twice (a redelivery) is the same dispatch.
    #[tokio::test]
    async fn dispatches_are_ordered_per_conversation_and_redeliveries_are_the_same_dispatch() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
        let (first, created) =
            ConversationDispatches::record(tx.as_mut(), ORG, &message("msg:1", "autonomous"))
                .await
                .expect("first");
        assert!(created);
        assert_eq!((first.seq, first.state.as_str()), (1, "launching"));
        let (second, _) =
            ConversationDispatches::record(tx.as_mut(), ORG, &message("msg:2", "autonomous"))
                .await
                .expect("second");
        assert_eq!(second.seq, 2);
        let (again, created) =
            ConversationDispatches::record(tx.as_mut(), ORG, &message("msg:1", "autonomous"))
                .await
                .expect("redelivery");
        assert!(!created, "a redelivered message is not recorded again");
        assert_eq!(again.dispatch_id, first.dispatch_id);
        let other = NewDispatch {
            conversation_id: "43",
            ..message("msg:1", "autonomous")
        };
        let (elsewhere, created) = ConversationDispatches::record(tx.as_mut(), ORG, &other)
            .await
            .expect("other chat");
        assert!(created);
        assert_eq!(elsewhere.seq, 1, "positions are per conversation");
        // Another bot in the same chat: its own conversation, its own
        // dispatch of the same platform message.
        let other_bot = NewDispatch {
            channel_id: "chan-2",
            ..message("msg:1", "autonomous")
        };
        let (theirs, created) = ConversationDispatches::record(tx.as_mut(), ORG, &other_bot)
            .await
            .expect("other bot");
        assert!(
            created,
            "another channel's copy of a message is its own dispatch"
        );
        assert_eq!(theirs.seq, 1, "positions are per channel");
        assert_ne!(theirs.dispatch_id, first.dispatch_id);
        let only_ours: Vec<String> =
            ConversationDispatches::unsettled(tx.as_mut(), ORG, &["chan-1".to_string()])
                .await
                .expect("unsettled")
                .into_iter()
                .map(|d| d.channel_id)
                .collect();
        assert!(
            !only_ours.is_empty() && only_ours.iter().all(|c| c == "chan-1"),
            "a channel's delivery sees only its own dispatches: {only_ours:?}"
        );
        let refused =
            ConversationDispatches::record(tx.as_mut(), ORG, &message("msg:3", "whenever")).await;
        assert!(refused.is_err(), "an unknown approval policy is refused");
        tx.commit().await.expect("commit");
    }

    /// Every transition leaves only the state it names, and delivery is
    /// recorded once.
    #[tokio::test]
    async fn transitions_are_conditional_and_delivery_is_recorded_once() {
        let db = Database::open_in_memory().await.expect("db");
        let mut tx = db.begin_tenant_tx(ORG).await.expect("tx");
        let (draft, _) =
            ConversationDispatches::record(tx.as_mut(), ORG, &message("msg:1", "draft"))
                .await
                .expect("record");
        let id = draft.dispatch_id.clone();
        assert!(
            !ConversationDispatches::set_delivered(tx.as_mut(), ORG, &id, Some(1))
                .await
                .expect("deliver early"),
            "a launching dispatch has nothing to deliver"
        );
        assert!(
            ConversationDispatches::set_running(tx.as_mut(), ORG, &id, "task-1")
                .await
                .unwrap()
        );
        assert!(
            !ConversationDispatches::set_running(tx.as_mut(), ORG, &id, "task-2")
                .await
                .unwrap(),
            "a running dispatch keeps its task"
        );
        let running = ConversationDispatches::get(tx.as_mut(), ORG, &id).await.unwrap().unwrap();
        assert_eq!(running.task_id.as_deref(), Some("task-1"));
        assert!(
            ConversationDispatches::set_finished(tx.as_mut(), ORG, &running, "the answer")
                .await
                .unwrap()
        );
        let held = ConversationDispatches::get(tx.as_mut(), ORG, &id).await.unwrap().unwrap();
        assert_eq!(held.state, "draft", "a draft-approval reply is held");
        assert!(
            !ConversationDispatches::set_delivered(tx.as_mut(), ORG, &id, Some(1))
                .await
                .unwrap(),
            "an undecided draft is not delivered"
        );
        assert!(
            ConversationDispatches::decide(tx.as_mut(), ORG, &id, true, Some("owner"))
                .await
                .unwrap()
        );
        assert!(
            !ConversationDispatches::decide(tx.as_mut(), ORG, &id, false, Some("owner"))
                .await
                .unwrap(),
            "a decided draft is final"
        );
        assert!(
            ConversationDispatches::set_delivered(tx.as_mut(), ORG, &id, Some(11))
                .await
                .unwrap()
        );
        assert!(
            !ConversationDispatches::set_delivered(tx.as_mut(), ORG, &id, Some(12))
                .await
                .unwrap(),
            "a delivery is recorded once"
        );
        let delivered = ConversationDispatches::get(tx.as_mut(), ORG, &id).await.unwrap().unwrap();
        assert_eq!(
            delivered.outbound_message_id,
            Some(11),
            "the first receipt stands"
        );
        assert!(delivered.delivered_at.is_some());
        assert!(
            ConversationDispatches::unsettled(tx.as_mut(), ORG, &["chan-1".to_string()])
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.expect("commit");
    }
}
