// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The first messages agents send to addresses they have no thread with
//! (`specs/Communication-Channels.md` EML-AREQ2; migration
//! `20261113000400_email_first_messages`).
//!
//! One row per message, keyed by the approval request whose decision lets it
//! go out. The row keeps what the request does not (mailbox, subject, owner)
//! and, above all, the **state** that makes the send happen exactly once:
//! [`EmailOutbound::claim`] moves `awaiting` to `sending` in one conditional
//! update, so of two concurrent senders only one wins.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]).

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;
use crate::email_agent_messages::{EmailThreadOwner, EmailThreadOwnerKind};

/// Where a first message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundState {
    /// Not sent; waits on its approval request.
    Awaiting,
    /// One sender claimed it and is sending it.
    Sending,
    /// Sent and recorded.
    Sent,
    /// Never sent: refused when it was due (the address is suppressed).
    Refused,
}

impl OutboundState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Awaiting => "awaiting",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Refused => "refused",
        }
    }

    /// The state stored as `value`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "awaiting" => Some(Self::Awaiting),
            "sending" => Some(Self::Sending),
            "sent" => Some(Self::Sent),
            "refused" => Some(Self::Refused),
            _ => None,
        }
    }
}

/// One stored first message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredOutbound {
    /// The approval request that decides it.
    pub request_id: String,
    /// The `channels` row of the mailbox it leaves from.
    pub channel_id: String,
    /// The recipient, normalized.
    pub to_address: String,
    /// The subject.
    pub subject: String,
    /// Who owns the thread a reply is dispatched to.
    pub owner: EmailThreadOwner,
    /// Where it is.
    pub state: OutboundState,
    /// The sent message's `Message-ID`, once sent.
    pub message_id: Option<String>,
    /// The sent message's thread, once sent.
    pub thread_id: Option<String>,
    /// Why it was refused.
    pub refusal: Option<String>,
    /// For a reminder, the thread it belongs to and the message it replies to
    /// (a first message has none). A message with these is sent by the server
    /// when its request is decided.
    pub reply_to: Option<ReplyTarget>,
}

/// The thread a reminder belongs to and the message it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyTarget {
    /// The thread's root `Message-ID`.
    pub thread_id: String,
    /// The `Message-ID` of the message the reminder replies to.
    pub message_id: String,
}

/// A first message to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOutbound<'a> {
    /// The approval request that decides it.
    pub request_id: &'a str,
    /// The `channels` row of the mailbox it leaves from.
    pub channel_id: &'a str,
    /// The recipient, normalized.
    pub to_address: &'a str,
    /// The subject.
    pub subject: &'a str,
    /// Who owns the thread.
    pub owner: &'a EmailThreadOwner,
    /// For a reminder, the thread and message it answers.
    pub reply_to: Option<&'a ReplyTarget>,
}

/// The first messages agents sent, of one organization.
pub struct EmailOutbound;

const COLUMNS: &str = "request_id, channel_id, to_address, subject, owner_kind, owner_id, \
                       state, message_id, thread_id, refusal, reply_to_thread_id, \
                       reply_to_message_id";

impl EmailOutbound {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<StoredOutbound> {
        let kind: String = row.try_get("owner_kind")?;
        let state: String = row.try_get("state")?;
        Ok(StoredOutbound {
            request_id: row.try_get("request_id")?,
            channel_id: row.try_get("channel_id")?,
            to_address: row.try_get("to_address")?,
            subject: row.try_get("subject")?,
            owner: EmailThreadOwner {
                kind: EmailThreadOwnerKind::parse(&kind).ok_or_else(|| {
                    crate::Error::generic(format!("{kind} is not an email thread owner kind"))
                })?,
                id: row.try_get("owner_id")?,
            },
            state: OutboundState::parse(&state).ok_or_else(|| {
                crate::Error::generic(format!("{state} is not an outbound email state"))
            })?,
            message_id: row.try_get("message_id")?,
            thread_id: row.try_get("thread_id")?,
            refusal: row.try_get("refusal")?,
            reply_to: match (
                row.try_get::<Option<String>, _>("reply_to_thread_id")?,
                row.try_get::<Option<String>, _>("reply_to_message_id")?,
            ) {
                (Some(thread_id), Some(message_id)) => Some(ReplyTarget {
                    thread_id,
                    message_id,
                }),
                _ => None,
            },
        })
    }

    /// Record a first message that waits on its approval request.
    pub async fn create(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        new: &NewOutbound<'_>,
    ) -> crate::Result<StoredOutbound> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO email_outbound_messages \
             (org_id, request_id, channel_id, to_address, subject, owner_kind, owner_id, \
              state, created_at, updated_at, reply_to_thread_id, reply_to_message_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, 'awaiting', ?, ?, ?, ?)",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(new.request_id)
            .bind(new.channel_id)
            .bind(new.to_address)
            .bind(new.subject)
            .bind(new.owner.kind.as_str())
            .bind(&new.owner.id)
            .bind(&now)
            .bind(&now)
            .bind(new.reply_to.map(|target| target.thread_id.as_str()))
            .bind(new.reply_to.map(|target| target.message_id.as_str()))
            .execute(&mut *conn)
            .await?;
        Self::get(conn, org_id, new.request_id)
            .await?
            .ok_or_else(|| crate::Error::generic("a recorded outbound email is not readable"))
    }

    /// The first message decided by approval request `request_id`.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        request_id: &str,
    ) -> crate::Result<Option<StoredOutbound>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM email_outbound_messages \
                 WHERE org_id = ? AND request_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(request_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Move `from` to `to` in one conditional update (recording the ids of
    /// the sent message, or the refusal, when given); whether this call made
    /// the move (another sender's earlier move leaves it `false`).
    async fn transition(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        request_id: &str,
        from: OutboundState,
        to: OutboundState,
        sent_as: Option<(&str, &str)>,
        refusal: Option<&str>,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE email_outbound_messages \
             SET state = ?, updated_at = ?, \
                 message_id = COALESCE(?, message_id), \
                 thread_id = COALESCE(?, thread_id), \
                 refusal = COALESCE(?, refusal) \
             WHERE org_id = ? AND request_id = ? AND state = ?",
        );
        let (message_id, thread_id) = match sent_as {
            Some((message_id, thread_id)) => (Some(message_id), Some(thread_id)),
            None => (None, None),
        };
        let done = sqlx::query(&sql)
            .bind(to.as_str())
            .bind(&now)
            .bind(message_id)
            .bind(thread_id)
            .bind(refusal)
            .bind(org_id)
            .bind(request_id)
            .bind(from.as_str())
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Claim the message for sending: `awaiting` becomes `sending`. Only one
    /// caller gets `true`, so a message is sent once however many callers ask.
    pub async fn claim(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        request_id: &str,
    ) -> crate::Result<bool> {
        Self::transition(
            conn,
            org_id,
            request_id,
            OutboundState::Awaiting,
            OutboundState::Sending,
            None,
            None,
        )
        .await
    }

    /// Give a claim back after a send that certainly did not leave
    /// (`sending` becomes `awaiting`), so the next call may try again.
    pub async fn release(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        request_id: &str,
    ) -> crate::Result<bool> {
        Self::transition(
            conn,
            org_id,
            request_id,
            OutboundState::Sending,
            OutboundState::Awaiting,
            None,
            None,
        )
        .await
    }

    /// Record that the claimed message was sent as `message_id` on `thread_id`.
    pub async fn mark_sent(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        request_id: &str,
        message_id: &str,
        thread_id: &str,
    ) -> crate::Result<bool> {
        Self::transition(
            conn,
            org_id,
            request_id,
            OutboundState::Sending,
            OutboundState::Sent,
            Some((message_id, thread_id)),
            None,
        )
        .await
    }

    /// Record that the claimed message is never to be sent, for `reason`.
    pub async fn mark_refused(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        request_id: &str,
        reason: &str,
    ) -> crate::Result<bool> {
        Self::transition(
            conn,
            org_id,
            request_id,
            OutboundState::Sending,
            OutboundState::Refused,
            None,
            Some(reason),
        )
        .await
    }
}
