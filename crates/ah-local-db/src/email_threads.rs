// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The record of each external email thread an agent conducts, and of the
//! replies that reached it (`specs/Communication-Channels.md` EML-AREQ3;
//! migration `20261114000100_email_correspondence`).
//!
//! * [`EmailThreads`] keeps one row per thread: the counterparty, what was
//!   asked, when the last message went out, whose turn it is ([`ThreadTurn`]),
//!   the pending follow-up and, once closed, the [`ThreadOutcome`].
//! * Each reply is a row of its own ([`StoredReply`]), keyed by the thread
//!   and the reply's `Message-ID`, `new` until someone records what it says.
//!   The state lives in the row, so it outlives a restart, and a reply
//!   delivered twice is one row (and flips the thread's turn once).
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]); every query
//! names the organization, so one organization never reads another's threads.

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;
use crate::email_agent_messages::{EmailThreadOwner, EmailThreadOwnerKind};

/// How many replies one thread keeps. A counterparty that passed the
/// authentication gate can still write without end; past this the replies are
/// not recorded (the conversation dispatch still delivers them).
pub const MAX_REPLIES_PER_THREAD: i64 = 1000;

/// Whose move it is on a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadTurn {
    /// We wrote last; the counterparty owes an answer.
    Them,
    /// The counterparty answered; the answer is ours to act on.
    Us,
    /// Done; the thread's outcome says how it ended.
    Closed,
}

impl ThreadTurn {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Them => "them",
            Self::Us => "us",
            Self::Closed => "closed",
        }
    }

    /// The turn stored as `value`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "them" => Some(Self::Them),
            "us" => Some(Self::Us),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// How a closed thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadOutcome {
    /// The counterparty quoted.
    Quote,
    /// An order was placed.
    Order,
    /// The counterparty declined.
    Refusal,
    /// The counterparty never answered and we gave up.
    NoAnswer,
    /// Anything else (the note says what).
    Other,
}

impl ThreadOutcome {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quote => "quote",
            Self::Order => "order",
            Self::Refusal => "refusal",
            Self::NoAnswer => "no_answer",
            Self::Other => "other",
        }
    }

    /// The outcome stored as `value`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "quote" => Some(Self::Quote),
            "order" => Some(Self::Order),
            "refusal" => Some(Self::Refusal),
            "no_answer" => Some(Self::NoAnswer),
            "other" => Some(Self::Other),
            _ => None,
        }
    }
}

/// One stored thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredThread {
    /// The `Message-ID` of the thread's first message.
    pub thread_id: String,
    /// The `channels` row of the mailbox it runs through.
    pub channel_id: String,
    /// The first recipient of the thread's first message.
    pub counterparty: String,
    /// The thread's subject.
    pub subject: String,
    /// What was asked.
    pub asked: String,
    /// Who owns the thread (receives its replies).
    pub owner: EmailThreadOwner,
    /// Whose move it is.
    pub turn: ThreadTurn,
    /// When the newest message we sent left (RFC 3339).
    pub last_sent_at: String,
    /// The `Message-ID` of that message.
    pub last_sent_message_id: String,
    /// When the pending follow-up is due (RFC 3339).
    pub follow_up_at: Option<String>,
    /// The scheduled task that is the pending follow-up.
    pub follow_up_task_id: Option<String>,
    /// The reminder text prepared for the follow-up.
    pub follow_up_text: Option<String>,
    /// The approval request of the newest reminder the server prepared.
    pub reminder_request_id: Option<String>,
    /// How the thread ended, once closed.
    pub outcome: Option<ThreadOutcome>,
    /// The closing note.
    pub outcome_note: Option<String>,
    /// When the record was made.
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
}

/// A message an agent sent, as it touches the thread record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentOnThread<'a> {
    /// The thread's root `Message-ID`.
    pub thread_id: &'a str,
    /// The mailbox it left from.
    pub channel_id: &'a str,
    /// The message's own `Message-ID`.
    pub message_id: &'a str,
    /// The first recipient (the counterparty of a thread this message opens).
    pub counterparty: &'a str,
    /// The thread's subject.
    pub subject: &'a str,
    /// Who owns the thread.
    pub owner: &'a EmailThreadOwner,
}

/// Whether a reply is new or its content is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyState {
    /// Arrived; nobody recorded what it says.
    New,
    /// A summary is recorded.
    Recorded,
}

impl ReplyState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Recorded => "recorded",
        }
    }

    /// The state stored as `value`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "new" => Some(Self::New),
            "recorded" => Some(Self::Recorded),
            _ => None,
        }
    }
}

/// One stored reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredReply {
    /// The reply's `Message-ID`, without angle brackets.
    pub message_id: String,
    /// Who wrote it (its `From`).
    pub sender: String,
    /// The start of its text.
    pub excerpt: String,
    /// When it arrived (RFC 3339).
    pub received_at: String,
    /// New, or recorded.
    pub state: ReplyState,
    /// What the reply says, once recorded.
    pub summary: Option<String>,
    /// When it was recorded.
    pub recorded_at: Option<String>,
    /// Who recorded it.
    pub recorded_by: Option<String>,
}

/// A reply that reached a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReply<'a> {
    /// The reply's `Message-ID`, without angle brackets.
    pub message_id: &'a str,
    /// Who wrote it.
    pub sender: &'a str,
    /// The start of its text (already bounded by the caller).
    pub excerpt: &'a str,
}

/// What recording a reply did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyReceipt {
    /// The reply is new: its row was made and the thread is on our turn.
    Recorded,
    /// The reply was already recorded (a redelivery); nothing changed.
    Duplicate,
    /// The thread already holds [`MAX_REPLIES_PER_THREAD`] replies.
    Capped,
    /// The thread has no record.
    NoThread,
}

/// What recording a reply's summary did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyRecordOutcome {
    /// The summary is stored and the reply is `recorded`.
    Recorded,
    /// The thread has no such reply.
    NotFound,
}

/// The threads agents conduct, of one organization.
pub struct EmailThreads;

const THREAD_COLUMNS: &str = "thread_id, channel_id, counterparty, subject, asked, owner_kind, \
    owner_id, turn, last_sent_at, last_sent_message_id, follow_up_at, follow_up_task_id, \
    follow_up_text, reminder_request_id, outcome, outcome_note, created_at, updated_at";

const REPLY_COLUMNS: &str =
    "message_id, sender, excerpt, received_at, state, summary, recorded_at, recorded_by";

impl EmailThreads {
    fn map_thread(row: &sqlx::any::AnyRow) -> crate::Result<StoredThread> {
        let kind: String = row.try_get("owner_kind")?;
        let turn: String = row.try_get("turn")?;
        let outcome: Option<String> = row.try_get("outcome")?;
        Ok(StoredThread {
            thread_id: row.try_get("thread_id")?,
            channel_id: row.try_get("channel_id")?,
            counterparty: row.try_get("counterparty")?,
            subject: row.try_get("subject")?,
            asked: row.try_get("asked")?,
            owner: EmailThreadOwner {
                kind: EmailThreadOwnerKind::parse(&kind).ok_or_else(|| {
                    crate::Error::generic(format!("{kind} is not an email thread owner kind"))
                })?,
                id: row.try_get("owner_id")?,
            },
            turn: ThreadTurn::parse(&turn)
                .ok_or_else(|| crate::Error::generic(format!("{turn} is not a thread turn")))?,
            last_sent_at: row.try_get("last_sent_at")?,
            last_sent_message_id: row.try_get("last_sent_message_id")?,
            follow_up_at: row.try_get("follow_up_at")?,
            follow_up_task_id: row.try_get("follow_up_task_id")?,
            follow_up_text: row.try_get("follow_up_text")?,
            reminder_request_id: row.try_get("reminder_request_id")?,
            outcome: outcome
                .map(|value| {
                    ThreadOutcome::parse(&value).ok_or_else(|| {
                        crate::Error::generic(format!("{value} is not a thread outcome"))
                    })
                })
                .transpose()?,
            outcome_note: row.try_get("outcome_note")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    fn map_reply(row: &sqlx::any::AnyRow) -> crate::Result<StoredReply> {
        let state: String = row.try_get("state")?;
        Ok(StoredReply {
            message_id: row.try_get("message_id")?,
            sender: row.try_get("sender")?,
            excerpt: row.try_get("excerpt")?,
            received_at: row.try_get("received_at")?,
            state: ReplyState::parse(&state)
                .ok_or_else(|| crate::Error::generic(format!("{state} is not a reply state")))?,
            summary: row.try_get("summary")?,
            recorded_at: row.try_get("recorded_at")?,
            recorded_by: row.try_get("recorded_by")?,
        })
    }

    /// Record that a message was sent on a thread. `opens` makes the record
    /// when the thread has none (its first message); otherwise only a thread
    /// that is recorded changes. A message we send puts the thread on their
    /// turn (we wait for an answer) and reopens a closed one.
    pub async fn record_sent(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        sent: &SentOnThread<'_>,
        opens: bool,
    ) -> crate::Result<()> {
        let now = db_now_conn(conn).await?;
        if opens {
            let sql = portable_conn(
                conn,
                "INSERT INTO email_threads \
                 (org_id, thread_id, channel_id, counterparty, subject, asked, owner_kind, \
                  owner_id, turn, last_sent_at, last_sent_message_id, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'them', ?, ?, ?, ?) \
                 ON CONFLICT (org_id, thread_id) DO NOTHING",
            );
            sqlx::query(&sql)
                .bind(org_id)
                .bind(sent.thread_id)
                .bind(sent.channel_id)
                .bind(sent.counterparty)
                .bind(sent.subject)
                .bind(sent.subject)
                .bind(sent.owner.kind.as_str())
                .bind(&sent.owner.id)
                .bind(&now)
                .bind(sent.message_id)
                .bind(&now)
                .bind(&now)
                .execute(&mut *conn)
                .await?;
            // A first message recorded twice (a redelivered send) is the same
            // thread: no row change beyond the insert above.
            if sent.thread_id == sent.message_id {
                return Ok(());
            }
        }
        let sql = portable_conn(
            conn,
            "UPDATE email_threads \
             SET turn = 'them', last_sent_at = ?, last_sent_message_id = ?, \
                 outcome = NULL, outcome_note = NULL, updated_at = ? \
             WHERE org_id = ? AND thread_id = ?",
        );
        sqlx::query(&sql)
            .bind(&now)
            .bind(sent.message_id)
            .bind(&now)
            .bind(org_id)
            .bind(sent.thread_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The thread `thread_id`.
    pub async fn get(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
    ) -> crate::Result<Option<StoredThread>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {THREAD_COLUMNS} FROM email_threads WHERE org_id = ? AND thread_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(thread_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map_thread).transpose()
    }

    /// The organization's threads, those needing attention first (our turn),
    /// then the most recently changed. `turn` narrows to one turn.
    pub async fn list(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        turn: Option<ThreadTurn>,
        limit: i64,
    ) -> crate::Result<Vec<StoredThread>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {THREAD_COLUMNS} FROM email_threads \
                 WHERE org_id = ? AND (? IS NULL OR turn = ?) \
                 ORDER BY CASE turn WHEN 'us' THEN 0 WHEN 'them' THEN 1 ELSE 2 END, \
                          updated_at DESC, thread_id \
                 LIMIT ?"
            ),
        );
        let wanted = turn.map(ThreadTurn::as_str);
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(wanted)
            .bind(wanted)
            .bind(limit)
            .fetch_all(&mut *conn)
            .await?;
        rows.iter().map(Self::map_thread).collect()
    }

    /// Record a reply that reached the thread: its row (`new`), the thread on
    /// our turn and its pending follow-up cleared (the caller deletes the
    /// scheduled task first, so a crash in between redelivers into a state
    /// that still names it). A reply already recorded changes nothing.
    pub async fn receive_reply(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        reply: &NewReply<'_>,
    ) -> crate::Result<ReplyReceipt> {
        if Self::get(conn, org_id, thread_id).await?.is_none() {
            return Ok(ReplyReceipt::NoThread);
        }
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO email_thread_replies \
             (org_id, thread_id, message_id, sender, excerpt, received_at, state) \
             SELECT ?, ?, ?, ?, ?, ?, 'new' \
             WHERE (SELECT COUNT(*) FROM email_thread_replies \
                    WHERE org_id = ? AND thread_id = ?) < ? \
             ON CONFLICT (org_id, thread_id, message_id) DO NOTHING",
        );
        let inserted = sqlx::query(&sql)
            .bind(org_id)
            .bind(thread_id)
            .bind(reply.message_id)
            .bind(reply.sender)
            .bind(reply.excerpt)
            .bind(&now)
            .bind(org_id)
            .bind(thread_id)
            .bind(MAX_REPLIES_PER_THREAD)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        if inserted == 0 {
            // Either the same reply again, or the thread is full.
            let sql = portable_conn(
                conn,
                "SELECT COUNT(*) AS n FROM email_thread_replies \
                 WHERE org_id = ? AND thread_id = ? AND message_id = ?",
            );
            let known: i64 = sqlx::query(&sql)
                .bind(org_id)
                .bind(thread_id)
                .bind(reply.message_id)
                .fetch_one(&mut *conn)
                .await?
                .try_get("n")?;
            return Ok(if known > 0 {
                ReplyReceipt::Duplicate
            } else {
                ReplyReceipt::Capped
            });
        }
        let sql = portable_conn(
            conn,
            "UPDATE email_threads \
             SET turn = 'us', outcome = NULL, outcome_note = NULL, \
                 follow_up_at = NULL, follow_up_task_id = NULL, follow_up_text = NULL, \
                 updated_at = ? \
             WHERE org_id = ? AND thread_id = ?",
        );
        sqlx::query(&sql)
            .bind(&now)
            .bind(org_id)
            .bind(thread_id)
            .execute(&mut *conn)
            .await?;
        Ok(ReplyReceipt::Recorded)
    }

    /// The replies of the thread, oldest first.
    pub async fn replies(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
    ) -> crate::Result<Vec<StoredReply>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {REPLY_COLUMNS} FROM email_thread_replies \
                 WHERE org_id = ? AND thread_id = ? ORDER BY received_at, message_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(thread_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map_reply).collect()
    }

    /// Whether the thread already holds the reply `message_id`.
    pub async fn has_reply(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        message_id: &str,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "SELECT COUNT(*) AS n FROM email_thread_replies \
             WHERE org_id = ? AND thread_id = ? AND message_id = ?",
        );
        let known: i64 = sqlx::query(&sql)
            .bind(org_id)
            .bind(thread_id)
            .bind(message_id)
            .fetch_one(&mut *conn)
            .await?
            .try_get("n")?;
        Ok(known > 0)
    }

    /// How many of the thread's replies are still `new`.
    pub async fn new_reply_count(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
    ) -> crate::Result<i64> {
        let sql = portable_conn(
            conn,
            "SELECT COUNT(*) AS n FROM email_thread_replies \
             WHERE org_id = ? AND thread_id = ? AND state = 'new'",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(thread_id)
            .fetch_one(&mut *conn)
            .await?
            .try_get("n")?)
    }

    /// Store what the reply `message_id` says; it is `recorded` from then on.
    /// Recording again replaces the summary (a correction).
    pub async fn record_summary(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        message_id: &str,
        summary: &str,
        recorded_by: &str,
    ) -> crate::Result<ReplyRecordOutcome> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE email_thread_replies \
             SET state = 'recorded', summary = ?, recorded_at = ?, recorded_by = ? \
             WHERE org_id = ? AND thread_id = ? AND message_id = ?",
        );
        let changed = sqlx::query(&sql)
            .bind(summary)
            .bind(&now)
            .bind(recorded_by)
            .bind(org_id)
            .bind(thread_id)
            .bind(message_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(if changed > 0 {
            ReplyRecordOutcome::Recorded
        } else {
            ReplyRecordOutcome::NotFound
        })
    }

    /// Set what was asked.
    pub async fn set_asked(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        asked: &str,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE email_threads SET asked = ?, updated_at = ? WHERE org_id = ? AND thread_id = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(asked)
            .bind(&now)
            .bind(org_id)
            .bind(thread_id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0)
    }

    /// Record the pending follow-up: the scheduled task `task_id` due at
    /// `at`, with the reminder `text` prepared for it.
    pub async fn set_follow_up(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        at: &str,
        task_id: &str,
        text: Option<&str>,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE email_threads \
             SET follow_up_at = ?, follow_up_task_id = ?, follow_up_text = ?, updated_at = ? \
             WHERE org_id = ? AND thread_id = ? AND turn = 'them'",
        );
        Ok(sqlx::query(&sql)
            .bind(at)
            .bind(task_id)
            .bind(text)
            .bind(&now)
            .bind(org_id)
            .bind(thread_id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0)
    }

    /// Clear the pending follow-up, when it is the one `task_id` names (or
    /// whatever is pending, with `None`). Whether a follow-up was cleared.
    pub async fn clear_follow_up(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        task_id: Option<&str>,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE email_threads \
             SET follow_up_at = NULL, follow_up_task_id = NULL, follow_up_text = NULL, \
                 updated_at = ? \
             WHERE org_id = ? AND thread_id = ? AND follow_up_task_id IS NOT NULL \
               AND (? IS NULL OR follow_up_task_id = ?)",
        );
        Ok(sqlx::query(&sql)
            .bind(&now)
            .bind(org_id)
            .bind(thread_id)
            .bind(task_id)
            .bind(task_id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0)
    }

    /// Record the approval request of the reminder the server prepared.
    pub async fn set_reminder(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        request_id: &str,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE email_threads SET reminder_request_id = ?, updated_at = ? \
             WHERE org_id = ? AND thread_id = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(request_id)
            .bind(&now)
            .bind(org_id)
            .bind(thread_id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0)
    }

    /// Close the thread with `outcome`. Any pending follow-up is cleared (the
    /// caller deletes its task).
    pub async fn close(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        thread_id: &str,
        outcome: ThreadOutcome,
        note: Option<&str>,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE email_threads \
             SET turn = 'closed', outcome = ?, outcome_note = ?, \
                 follow_up_at = NULL, follow_up_task_id = NULL, follow_up_text = NULL, \
                 updated_at = ? \
             WHERE org_id = ? AND thread_id = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(outcome.as_str())
            .bind(note)
            .bind(&now)
            .bind(org_id)
            .bind(thread_id)
            .execute(&mut *conn)
            .await?
            .rows_affected()
            > 0)
    }
}
