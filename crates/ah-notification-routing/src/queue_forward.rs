// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **queue-write protocol**: how a viewer process hands the writes of the
//! agent notification channel to the daemon that owns the database
//! (`specs/Agent-Notification-Channel.md` § "The daemon is the single writer").
//!
//! ## Why
//!
//! A launcher, a recorder or a reviewer (a *viewer*) used to open
//! `daemon.sqlite` and append, supersede and retract queue entries itself. SQLite
//! admits one writer at a time, so with several long-running viewers and the
//! daemon's own workers every writer queued behind every other one, and a launch
//! that only wanted to say "I finished" waited minutes on
//! `(code: 5) database is locked`. The daemon is already the one process that
//! must write the file; this module lets the viewers ask it to.
//!
//! ## Shape
//!
//! Three pieces, deliberately small:
//!
//! - [`QueueWrite`] is one write and [`QueueWriteReply`] its outcome. They are
//!   serde types because the transport (`ah-server`'s control socket) carries
//!   them as opaque JSON, so this crate owns the contract and the transport
//!   owns only the framing and who may speak.
//! - [`QueueWriteForwarder`] is the viewer's side: a [`AgentEventQueue`] built
//!   with one hands its three mutating calls to it instead of opening a write
//!   transaction. The forwarder says when the daemon is *unavailable* (nobody
//!   listening, an older daemon, a daemon of another database), and the queue
//!   then writes directly, exactly as before, so no combination of old and new
//!   binaries loses a notification.
//! - [`execute_queue_write`] is the daemon's side: it performs the write on the
//!   daemon's own queue, which re-applies the same admission and reserved
//!   source checks the viewer applied, so the daemon never trusts a viewer's
//!   claim that an event is admitted.
//!
//! ## Smooth upgrade
//!
//! Both directions of version skew are covered by construction. A new viewer
//! meeting an old daemon gets [`ForwardUnavailable`] (the old daemon closes the
//! connection on the unknown request) and writes directly. An old viewer meeting
//! a new daemon never forwards at all and writes directly, which the daemon
//! tolerates because its own writes wait on SQLite's busy handler like any other
//! writer's.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use chrono::{DateTime, Utc};

use crate::agent_event::{EventId, NewEvent, NotificationEvent};
use crate::agent_event_queue::{
    AgentEventQueue, BatchClaim, ClaimOutcome, Drained, QueueError, Retraction, Supersession,
};
use crate::agent_session_presence::MonitorPresence;

/// The version of this protocol. A request carrying another version is
/// answered [`RefusalKind::UnsupportedVersion`] rather than interpreted, and the
/// viewer then writes directly.
pub const QUEUE_WRITE_PROTOCOL_VERSION: u32 = 1;

/// How long the daemon works on one write before it gives up, rolls the write's
/// transaction back and answers [`RefusalKind::Failed`]. It is **shorter than
/// the viewer's deadline** (`ah-server`'s `QUEUE_WRITE_DEADLINE`, 5 s) on
/// purpose: a daemon that kept working after its viewer stopped waiting could
/// still commit a drain or a claim, move the reader's cursor, and have its
/// reply thrown away, so the events it handed over would be lost to the agent.
/// Giving up first makes the viewer's "no answer" mean "nothing was done",
/// except in the last instants before the deadline.
pub const DAEMON_WRITE_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

/// One write a viewer asks the daemon to perform.
///
/// Internally tagged (`op`), so a daemon that does not know a newer operation
/// fails to decode it and answers [`RefusalKind::Unsupported`], which the viewer
/// treats like an unavailable daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum QueueWrite {
    /// [`AgentEventQueue::append`].
    Append {
        org_id: String,
        session_id: String,
        event: NewEvent,
    },
    /// [`AgentEventQueue::supersede`].
    Supersede {
        org_id: String,
        session_id: String,
        prior: EventId,
        event: NewEvent,
    },
    /// [`AgentEventQueue::retract`].
    Retract {
        org_id: String,
        session_id: String,
        id: EventId,
    },
    /// Mirror a published `session.*` event into the recipient's workspace feed
    /// (`ah_local_db::workspace_feed::record_session_notification`). Not a queue
    /// write, but a write of the same file by the same viewer for the same
    /// event, so it travels the same way. [`execute_queue_write`] refuses it:
    /// the feed lives in `ah-local-db`, which this crate does not depend on, so
    /// the daemon's executor handles it before delegating.
    MirrorToFeed {
        org_id: String,
        recipient_session: String,
        event_id: EventId,
        kind: String,
        summary: String,
        subject: Option<String>,
        observed_at: String,
    },
    /// [`MonitorPresence::heartbeat`]: the session's monitor is alive.
    Heartbeat {
        org_id: String,
        session_id: String,
        position: EventId,
        now: DateTime<Utc>,
    },
    /// [`MonitorPresence::record_delivery_above`].
    RecordDelivery {
        org_id: String,
        session_id: String,
        readers: Vec<String>,
        through: EventId,
        now: DateTime<Utc>,
    },
    /// [`MonitorPresence::withdraw`].
    Withdraw { org_id: String, session_id: String },
    /// [`AgentEventQueue::drain_for_reader_above`].
    Drain {
        org_id: String,
        session_id: String,
        reader: String,
        floors: Vec<String>,
        max_events: usize,
    },
    /// [`AgentEventQueue::claim_unless_delivered_elsewhere`].
    Claim {
        org_id: String,
        session_id: String,
        reader: String,
        claim: BatchClaim,
        competing: Vec<String>,
        now: DateTime<Utc>,
    },
    /// [`AgentEventQueue::advance_reader_cursor`].
    AdvanceCursor {
        org_id: String,
        session_id: String,
        reader: String,
        expected: EventId,
        to: EventId,
    },
}

/// A [`QueueWrite`] addressed to the daemon that owns `database`.
///
/// The database travels with the request because a viewer may publish into a
/// file other than the default one (the supervisor channel names its
/// supervisor's database), and a daemon that does not own that file must say so
/// rather than write another file's queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueWriteRequest {
    pub version: u32,
    /// The SQLite file the write is for, as the viewer opened it.
    pub database: PathBuf,
    #[serde(flatten)]
    pub write: QueueWrite,
}

impl QueueWriteRequest {
    /// A request at the current protocol version.
    #[must_use]
    pub fn new(database: PathBuf, write: QueueWrite) -> Self {
        Self {
            version: QUEUE_WRITE_PROTOCOL_VERSION,
            database,
            write,
        }
    }
}

/// Why the daemon did not perform a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalKind {
    /// The request named a database this daemon does not own. The viewer writes
    /// it directly.
    WrongDatabase,
    /// The request's protocol version is not one this daemon speaks. The viewer
    /// writes directly.
    UnsupportedVersion,
    /// The request could not be decoded (an operation a newer viewer added).
    /// The viewer writes directly.
    Unsupported,
    /// The daemon's allowlist does not admit the kind. The viewer's did, so the
    /// two disagree about the allowlist (version skew), and the viewer writes
    /// directly, as the binary it is says it may.
    ///
    /// This is a version matter, not a decision about the peer: admission here is
    /// the per-producer allowlist of event kinds ([`crate::AdmissionAllowlist`]),
    /// so an older daemon that does not know a newer viewer's kind answers it. A
    /// refusal of the peer itself is the control socket's gate, which answers
    /// [`Self::Failed`] with no fallback (RA-M1b S4a). A reader that appends
    /// nothing (the LLM API proxy: an empty allowlist, claims and cursor moves
    /// only) cannot be refused this way.
    NotAdmitted,
    /// The event claimed the reserved retraction source.
    ReservedSource,
    /// [`QueueError::CannotSupersede`], with the reason in the message.
    CannotSupersede,
    /// [`QueueError::UnknownEvent`].
    UnknownEvent,
    /// The daemon could not even start on the write (it could not open its own
    /// notification store, for instance for lack of descriptors). Nothing was
    /// attempted, so the viewer writes directly, as it does for an absent daemon.
    Unavailable,
    /// The daemon tried and its database failed (including a lock wait that
    /// timed out). Not retried by writing directly: the viewer would only add
    /// itself to the contention it is meant to avoid.
    Failed,
}

impl RefusalKind {
    /// Whether the viewer should fall back to writing the file itself.
    #[must_use]
    pub fn falls_back_to_direct_write(self) -> bool {
        matches!(
            self,
            Self::WrongDatabase
                | Self::UnsupportedVersion
                | Self::Unsupported
                | Self::NotAdmitted
                | Self::Unavailable
        )
    }
}

/// The daemon's answer to a [`QueueWriteRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum QueueWriteReply {
    Appended {
        event: NotificationEvent,
    },
    Superseded {
        replaced: NotificationEvent,
        replacement: NotificationEvent,
    },
    Retracted {
        superseded: NotificationEvent,
        retraction: NotificationEvent,
    },
    Mirrored,
    /// A heartbeat or a withdrawal was recorded.
    Recorded,
    /// [`QueueWrite::RecordDelivery`]: how far the injecting readers have got.
    Delivered {
        furthest: EventId,
    },
    Drained {
        drained: Drained,
    },
    Claimed {
        claim_outcome: ClaimOutcome,
    },
    Advanced {
        moved: bool,
    },
    Refused {
        kind: RefusalKind,
        message: String,
    },
}

impl QueueWriteReply {
    fn refused(kind: RefusalKind, message: impl Into<String>) -> Self {
        Self::Refused {
            kind,
            message: message.into(),
        }
    }
}

/// The daemon could not be used for this write at all, and the caller should
/// write directly. Carries why, for the log line that says the write was not
/// forwarded.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ForwardUnavailable(pub String);

/// The viewer's side of the protocol: deliver one write to the daemon that owns
/// the database.
#[async_trait::async_trait]
pub trait QueueWriteForwarder: Send + Sync + std::fmt::Debug {
    /// `Err` means the daemon was not reached (none running, an older daemon, a
    /// transport failure, or an answer that did not parse): the caller writes
    /// directly. `Ok` is the daemon's answer, which may itself be a refusal.
    async fn forward(&self, write: QueueWrite) -> Result<QueueWriteReply, ForwardUnavailable>;
}

/// Perform `write` on `queue`, the daemon's own queue, and describe the
/// outcome. A queue operation never panics and never returns an `Err`: every
/// failure is a [`QueueWriteReply::Refused`], because the answer is serialised
/// back to a peer that must be able to tell why.
///
/// [`QueueWrite::MirrorToFeed`] is refused here (module docs); the caller that
/// owns the feed handles it first.
pub async fn execute_queue_write(queue: &AgentEventQueue, write: QueueWrite) -> QueueWriteReply {
    match write {
        QueueWrite::Append {
            org_id,
            session_id,
            event,
        } => match queue.append_directly(&org_id, &session_id, event).await {
            Ok(event) => QueueWriteReply::Appended { event },
            Err(error) => refusal_of(error),
        },
        QueueWrite::Supersede {
            org_id,
            session_id,
            prior,
            event,
        } => match queue.supersede_directly(&org_id, &session_id, prior, event).await {
            Ok(Supersession {
                replaced,
                replacement,
            }) => QueueWriteReply::Superseded {
                replaced,
                replacement,
            },
            Err(error) => refusal_of(error),
        },
        QueueWrite::Retract {
            org_id,
            session_id,
            id,
        } => match queue.retract_directly(&org_id, &session_id, id).await {
            Ok(Retraction {
                superseded,
                retraction,
            }) => QueueWriteReply::Retracted {
                superseded,
                retraction,
            },
            Err(error) => refusal_of(error),
        },
        QueueWrite::Heartbeat {
            org_id,
            session_id,
            position,
            now,
        } => match presence_of(queue).heartbeat_directly(&org_id, &session_id, position, now).await
        {
            Ok(()) => QueueWriteReply::Recorded,
            Err(error) => refusal_of(error),
        },
        QueueWrite::RecordDelivery {
            org_id,
            session_id,
            readers,
            through,
            now,
        } => {
            let readers: Vec<&str> = readers.iter().map(String::as_str).collect();
            match presence_of(queue)
                .record_delivery_above_directly(&org_id, &session_id, &readers, through, now)
                .await
            {
                Ok(furthest) => QueueWriteReply::Delivered { furthest },
                Err(error) => refusal_of(error),
            }
        }
        QueueWrite::Withdraw { org_id, session_id } => {
            match presence_of(queue).withdraw_directly(&org_id, &session_id).await {
                Ok(()) => QueueWriteReply::Recorded,
                Err(error) => refusal_of(error),
            }
        }
        QueueWrite::Drain {
            org_id,
            session_id,
            reader,
            floors,
            max_events,
        } => {
            let floors: Vec<&str> = floors.iter().map(String::as_str).collect();
            match queue
                .drain_for_reader_above_directly(&org_id, &session_id, &reader, &floors, max_events)
                .await
            {
                Ok(drained) => QueueWriteReply::Drained { drained },
                Err(error) => refusal_of(error),
            }
        }
        QueueWrite::Claim {
            org_id,
            session_id,
            reader,
            claim,
            competing,
            now,
        } => {
            let competing: Vec<&str> = competing.iter().map(String::as_str).collect();
            match queue
                .claim_unless_delivered_elsewhere_directly(
                    &org_id,
                    &session_id,
                    &reader,
                    claim,
                    &competing,
                    now,
                )
                .await
            {
                Ok(claim_outcome) => QueueWriteReply::Claimed { claim_outcome },
                Err(error) => refusal_of(error),
            }
        }
        QueueWrite::AdvanceCursor {
            org_id,
            session_id,
            reader,
            expected,
            to,
        } => match queue
            .advance_reader_cursor_directly(&org_id, &session_id, &reader, expected, to)
            .await
        {
            Ok(moved) => QueueWriteReply::Advanced { moved },
            Err(error) => refusal_of(error),
        },
        QueueWrite::MirrorToFeed { .. } => QueueWriteReply::refused(
            RefusalKind::Unsupported,
            "this executor does not own the workspace feed",
        ),
    }
}

/// Presence over the daemon's own pool: the executor writes it directly.
fn presence_of(queue: &AgentEventQueue) -> MonitorPresence {
    MonitorPresence::new(queue.pool().clone())
}

/// The refusal that describes `error`.
fn refusal_of(error: QueueError) -> QueueWriteReply {
    let kind = match &error {
        QueueError::Admission(_) => RefusalKind::NotAdmitted,
        QueueError::ReservedSource => RefusalKind::ReservedSource,
        QueueError::CannotSupersede { .. } => RefusalKind::CannotSupersede,
        QueueError::UnknownEvent { .. } => RefusalKind::UnknownEvent,
        _ => RefusalKind::Failed,
    };
    QueueWriteReply::refused(kind, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire form is the contract between two binaries that may be
    /// different versions, so it is pinned: the operation is a tag in the
    /// request object next to the database and version, not a nesting.
    #[test]
    fn a_request_serialises_flat_with_its_operation_tag() {
        let request = QueueWriteRequest::new(
            PathBuf::from("/db/daemon.sqlite"),
            QueueWrite::Retract {
                org_id: "org".into(),
                session_id: "ses".into(),
                id: 7,
            },
        );
        let json = serde_json::to_value(&request).expect("serialise");
        assert_eq!(
            json,
            serde_json::json!({
                "version": 1,
                "database": "/db/daemon.sqlite",
                "op": "retract",
                "org_id": "org",
                "session_id": "ses",
                "id": 7,
            })
        );
        let back: QueueWriteRequest = serde_json::from_value(json).expect("parse");
        assert_eq!(back, request);
    }

    /// An operation a newer viewer added does not parse, which is what lets an
    /// older daemon refuse it as [`RefusalKind::Unsupported`] instead of
    /// guessing.
    #[test]
    fn an_unknown_operation_does_not_parse() {
        let json = serde_json::json!({
            "version": 1,
            "database": "/db/daemon.sqlite",
            "op": "teleport",
        });
        assert!(serde_json::from_value::<QueueWriteRequest>(json).is_err());
    }

    #[test]
    fn only_version_skew_refusals_fall_back_to_a_direct_write() {
        use RefusalKind::*;
        for kind in [
            WrongDatabase,
            UnsupportedVersion,
            Unsupported,
            NotAdmitted,
            Unavailable,
        ] {
            assert!(kind.falls_back_to_direct_write(), "{kind:?}");
        }
        for kind in [ReservedSource, CannotSupersede, UnknownEvent, Failed] {
            assert!(!kind.falls_back_to_direct_write(), "{kind:?}");
        }
    }

    #[test]
    fn a_reply_round_trips() {
        let reply = QueueWriteReply::Refused {
            kind: RefusalKind::Failed,
            message: "database is locked".into(),
        };
        let json = serde_json::to_string(&reply).expect("serialise");
        assert_eq!(
            serde_json::from_str::<QueueWriteReply>(&json).expect("parse"),
            reply
        );
    }
}
