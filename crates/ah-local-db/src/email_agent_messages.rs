// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The messages an agent sent from an agent mailbox
//! (`specs/Communication-Channels.md` EML-AREQ1; migration
//! `20261113000100_email_agent_messages`).
//!
//! One row per outbound message, keyed by its RFC 5322 `Message-ID`
//! (<https://www.rfc-editor.org/rfc/rfc5322#section-3.6.4>), with the thread
//! it belongs to and the owner (an agent, a session or a task) a reply to it
//! is dispatched to. A message from a sender with no binding that names a
//! recorded message in `In-Reply-To` or `References` replies to a thread an
//! agent started.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]).

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// Who owns a thread: where a reply to it is dispatched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmailThreadOwnerKind {
    /// An agent (by name).
    Agent,
    /// A session.
    Session,
    /// A task.
    Task,
}

impl EmailThreadOwnerKind {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Session => "session",
            Self::Task => "task",
        }
    }

    /// The kind stored as `value`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "agent" => Some(Self::Agent),
            "session" => Some(Self::Session),
            "task" => Some(Self::Task),
            _ => None,
        }
    }
}

/// The owner of a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailThreadOwner {
    /// What the owner is.
    pub kind: EmailThreadOwnerKind,
    /// Its id (agent name, session id or task id).
    pub id: String,
}

/// One stored outbound message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAgentMessage {
    /// The `Message-ID`, without angle brackets.
    pub message_id: String,
    /// The `channels` row of the mailbox it left from.
    pub channel_id: String,
    /// The `Message-ID` of the first message of its thread.
    pub thread_id: String,
    /// The `To` addresses, comma-separated.
    pub recipients: String,
    /// The thread's subject.
    pub subject: String,
    /// Who owns the thread.
    pub owner: EmailThreadOwner,
    /// When it was sent.
    pub sent_at: String,
}

/// An outbound message to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentMessage<'a> {
    /// The `Message-ID`, with or without angle brackets.
    pub message_id: &'a str,
    /// The `channels` row of the mailbox it left from.
    pub channel_id: &'a str,
    /// The thread it belongs to; `None` starts a thread (the message is its
    /// own root).
    pub thread_id: Option<&'a str>,
    /// The `To` addresses.
    pub recipients: &'a [String],
    /// The thread's subject.
    pub subject: &'a str,
    /// Who owns the thread.
    pub owner: &'a EmailThreadOwner,
}

/// The messages agents sent, of one organization.
pub struct EmailAgentMessages;

const COLUMNS: &str =
    "message_id, channel_id, thread_id, recipients, subject, owner_kind, owner_id, sent_at";

/// A `Message-ID` as stored and compared: trimmed, without the angle
/// brackets of the header form. Empty when nothing is left.
pub fn normalize_message_id(raw: &str) -> String {
    raw.trim().trim_start_matches('<').trim_end_matches('>').trim().to_string()
}

impl EmailAgentMessages {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<StoredAgentMessage> {
        let kind: String = row.try_get("owner_kind")?;
        Ok(StoredAgentMessage {
            message_id: row.try_get("message_id")?,
            channel_id: row.try_get("channel_id")?,
            thread_id: row.try_get("thread_id")?,
            recipients: row.try_get("recipients")?,
            subject: row.try_get("subject")?,
            owner: EmailThreadOwner {
                kind: EmailThreadOwnerKind::parse(&kind).ok_or_else(|| {
                    crate::Error::generic(format!("{kind} is not an email thread owner kind"))
                })?,
                id: row.try_get("owner_id")?,
            },
            sent_at: row.try_get("sent_at")?,
        })
    }

    /// Record a message an agent sent. Recording the same message again
    /// keeps the first record. Returns the stored message.
    pub async fn record(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        new: &NewAgentMessage<'_>,
    ) -> crate::Result<StoredAgentMessage> {
        let message_id = normalize_message_id(new.message_id);
        if message_id.is_empty() {
            return Err(crate::Error::generic("an agent message needs a Message-ID"));
        }
        let thread_id =
            new.thread_id.map(normalize_message_id).unwrap_or_else(|| message_id.clone());
        if thread_id.is_empty() {
            return Err(crate::Error::generic("an agent message needs a thread"));
        }
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO email_agent_messages ({COLUMNS}, org_id) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, channel_id, message_id) DO NOTHING"
            ),
        );
        sqlx::query(&sql)
            .bind(&message_id)
            .bind(new.channel_id)
            .bind(&thread_id)
            .bind(new.recipients.join(","))
            .bind(new.subject)
            .bind(new.owner.kind.as_str())
            .bind(&new.owner.id)
            .bind(&now)
            .bind(org_id)
            .execute(&mut *conn)
            .await?;
        Self::get(conn, org_id, new.channel_id, &message_id)
            .await?
            .ok_or_else(|| crate::Error::generic("a recorded agent message is not readable"))
    }

    /// The message `message_id` the mailbox `channel_id` sent.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> crate::Result<Option<StoredAgentMessage>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM email_agent_messages \
                 WHERE org_id = ? AND channel_id = ? AND message_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(channel_id)
            .bind(normalize_message_id(message_id))
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The first of `candidate_ids` (in the order given) that names a message
    /// the mailbox `channel_id` sent: what a reply's `In-Reply-To` and
    /// `References` are looked up with.
    pub async fn first_sent(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        channel_id: &str,
        candidate_ids: &[String],
    ) -> crate::Result<Option<StoredAgentMessage>> {
        for candidate in candidate_ids {
            if let Some(found) = Self::get(conn, org_id, channel_id, candidate).await? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// Whether the organization `org_id` ever sent a message to `address`
    /// (any of its mailboxes, any `To` recipient). A bounce or a complaint
    /// naming an address the organization never wrote to is not about this
    /// organization's mail and must not suppress anything.
    pub async fn sent_to(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        address: &str,
    ) -> crate::Result<bool> {
        let wanted = crate::email_suppressions::normalize_address(address);
        if wanted.is_empty() {
            return Ok(false);
        }
        // `recipients` is a comma-separated list: narrow with LIKE (the
        // address's `%`, `_` and `\` escaped), then compare each element.
        let pattern = format!(
            "%{}%",
            wanted.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
        );
        let sql = portable_conn(
            conn,
            "SELECT recipients FROM email_agent_messages \
             WHERE org_id = ? AND lower(recipients) LIKE ? ESCAPE '\\'",
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(pattern).fetch_all(&mut *conn).await?;
        for row in rows {
            let recipients: String = row.try_get("recipients")?;
            if recipients
                .split(',')
                .any(|recipient| crate::email_suppressions::normalize_address(recipient) == wanted)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
