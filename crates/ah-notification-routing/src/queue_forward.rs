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
    /// The forwarded read ([`execute_queue_read`]): the session's lifecycle
    /// and the events after `after`, for an unsandboxed reader that holds no
    /// connection to the queue (`specs/Agent-Notification-Channel.md` § "The
    /// forwarded read"). Read-only. An older daemon fails to decode it and
    /// answers [`RefusalKind::Unsupported`].
    Read {
        org_id: String,
        session_id: String,
        after: EventId,
        /// How long the daemon may hold the request when nothing is past
        /// `after` (the long-poll); 0 answers at once. Capped at
        /// [`READ_MAX_WAIT`].
        #[serde(default)]
        wait_ms: u64,
        /// The daemon's change version the reader's last answer carried
        /// ([`QueueWriteReply::Read`]'s `version`). With it and a wait, the
        /// daemon waits first and answers `unchanged` without reading when
        /// nothing changed, so an idle reader costs no queue reads. Without
        /// it the daemon reads first (a reader's first request, and its
        /// periodic full read).
        #[serde(default)]
        since_version: Option<u64>,
    },
    /// The forwarded peek ([`AgentEventQueue::peek_for_reader_above`]), for a
    /// launcher's drain endpoint of a reader that claims what it delivers
    /// (`specs/Agent-Notification-Channel.md` § "The forwarded read", `peek`).
    /// Read-only, no wait, capped like [`QueueWrite::Read`].
    Peek {
        org_id: String,
        session_id: String,
        reader: String,
        floors: Vec<String>,
        max_events: usize,
    },
}

/// The most events one [`QueueWrite::Read`] answer holds.
pub const READ_MAX_EVENTS: usize = 200;

/// The most bytes of events (as JSON) one [`QueueWrite::Read`] answer holds;
/// an answer always holds at least one event when any is waiting.
pub const READ_MAX_BYTES: usize = 256 * 1024;

/// The longest a [`QueueWrite::Read`] is held waiting for an event.
pub const READ_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How many [`QueueWrite::Read`] waits one peer process may have held at once;
/// a further one is answered at once, without waiting.
pub const READ_MAX_WAITS_PER_PEER: usize = 4;

/// A session's lifecycle as a [`QueueWrite::Read`] answer states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadLifecycle {
    /// The session may still produce events.
    Live,
    /// The session ended: the events read after this lifecycle are its last.
    Ended,
    /// No such session in the organization (or another organization's).
    NoSuchSession,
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
    /// [`QueueWrite::Peek`]: the reader's next batch, not consumed.
    Peeked {
        peek: crate::agent_event_queue::ReaderPeek,
    },
    /// [`QueueWrite::Read`]: the lifecycle (read first), the events after the
    /// position asked about, and whether more were waiting past this page.
    Read {
        lifecycle: ReadLifecycle,
        events: Vec<NotificationEvent>,
        more: bool,
        /// The daemon's change version as of this answer's read, for the
        /// reader's next request (`since_version`).
        #[serde(default)]
        version: u64,
        /// Nothing changed since the request's `since_version` within its
        /// wait: nothing was read, and `lifecycle` and `events` say nothing.
        #[serde(default)]
        unchanged: bool,
        /// The newest event id in the session's queue as this answer read it
        /// (0 when empty, unknown or `unchanged`), for a reader that bounds
        /// a position it reports by it.
        #[serde(default)]
        latest: EventId,
    },
    Refused {
        kind: RefusalKind,
        message: String,
        /// The version-skew refusal a PostgreSQL hub's daemon answered as
        /// [`RefusalKind::Failed`] instead (`specs/Agent-Notification-Channel.md`
        /// § "The daemon is the single writer"): the viewer still sees `Failed`
        /// and never falls back, and a reader that counts version skew apart
        /// (an `Unsupported` here is a hub daemon older than the viewer) reads
        /// it here. Absent on every other reply; additive on the wire.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<RefusalKind>,
    },
}

impl QueueWriteReply {
    fn refused(kind: RefusalKind, message: impl Into<String>) -> Self {
        Self::Refused {
            kind,
            message: message.into(),
            replaces: None,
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
        QueueWrite::Peek {
            org_id,
            session_id,
            reader,
            floors,
            max_events,
        } => {
            let floors: Vec<&str> = floors.iter().map(String::as_str).collect();
            match queue
                .peek_for_reader_above(
                    &org_id,
                    &session_id,
                    &reader,
                    &floors,
                    max_events.min(READ_MAX_EVENTS),
                )
                .await
            {
                Ok(mut peek) => {
                    // The page's byte cap; what it cuts still waits.
                    let kept = within_read_bytes(&peek.events);
                    peek.remaining += peek.events.len() - kept;
                    peek.events.truncate(kept);
                    QueueWriteReply::Peeked { peek }
                }
                Err(error) => refusal_of(error),
            }
        }
        // Served by `execute_queue_read`, which the daemon's writer calls with
        // its change signals and the peer's wait budget.
        QueueWrite::Read { .. } => QueueWriteReply::refused(
            RefusalKind::Unsupported,
            "reads are served by execute_queue_read",
        ),
    }
}

/// Serve a forwarded read ([`QueueWrite::Read`]) on `queue`, the daemon's own
/// (`specs/Agent-Notification-Channel.md` § "The forwarded read").
///
/// The lifecycle is read first and then the events, as the database route
/// reads them, so an `Ended` answer's events are the session's last. One answer
/// holds at most [`READ_MAX_EVENTS`] events and [`READ_MAX_BYTES`] of them.
///
/// `wait` is the long-poll (the caller has already capped it, at
/// [`READ_MAX_WAIT`] and by the peer's held waits). When nothing is past
/// `after` and the session is live, the request is held on `signals` until a
/// change or the wait ends, and then read again. The signal version is taken
/// before the first read, so a change committed between that read and the
/// wait ends the wait at once ([`QueueSignals::current_version`]).
///
/// Nothing is written: no cursor, no claim, no presence.
pub async fn execute_queue_read(
    queue: &AgentEventQueue,
    signals: &crate::queue_signal::QueueSignals,
    org_id: &str,
    session_id: &str,
    after: EventId,
    since_version: Option<u64>,
    wait: std::time::Duration,
) -> QueueWriteReply {
    let wait = wait.min(READ_MAX_WAIT);
    // A reader that says what it has seen waits first: an idle session then
    // costs no read of the queue, only the held request. The session's end is
    // not a queue change (its status is written outside the queue), so the
    // record is read first, and an ended session is answered at once, as the
    // drain endpoint's held wait answers it. With no wait (a peer past its
    // share of held waits) the same check is made at once: unchanged, or the
    // page. Answering it with the page regardless told a reader that nothing
    // had happened as if something had, and one that waits again on a change
    // looped (ra-cli-start's review of the readers, 3a).
    if let Some(since) = since_version {
        match session_lifecycle(queue, org_id, session_id).await {
            Ok(ReadLifecycle::Live) => {}
            Ok(_) => {
                return match read_page(queue, signals, org_id, session_id, after).await {
                    Ok(page) => page,
                    Err(error) => refusal_of(error),
                };
            }
            Err(error) => return refusal_of(error),
        }
        let outcome = signals.wait(org_id, session_id, since, wait).await;
        if !outcome.changed {
            return QueueWriteReply::Read {
                lifecycle: ReadLifecycle::Live,
                events: Vec::new(),
                more: false,
                version: since,
                unchanged: true,
                latest: 0,
            };
        }
        return match read_page(queue, signals, org_id, session_id, after).await {
            Ok(page) => page,
            Err(error) => refusal_of(error),
        };
    }
    let first = match read_page(queue, signals, org_id, session_id, after).await {
        Ok(page) => page,
        Err(error) => return refusal_of(error),
    };
    let QueueWriteReply::Read {
        lifecycle,
        events,
        version,
        ..
    } = &first
    else {
        return first;
    };
    if !events.is_empty() || *lifecycle != ReadLifecycle::Live || wait.is_zero() {
        return first;
    }
    let outcome = signals.wait(org_id, session_id, *version, wait).await;
    if !outcome.changed {
        return first;
    }
    match read_page(queue, signals, org_id, session_id, after).await {
        Ok(page) => page,
        Err(error) => refusal_of(error),
    }
}

/// How many of `events`, from the first, fit [`READ_MAX_BYTES`] as JSON; at
/// least one when there is any, so a page always makes progress.
fn within_read_bytes(events: &[NotificationEvent]) -> usize {
    let mut bytes = 0usize;
    let mut kept = 0usize;
    for event in events {
        let size = serde_json::to_vec(event).map_or(0, |json| json.len());
        if kept > 0 && bytes + size > READ_MAX_BYTES {
            break;
        }
        bytes += size;
        kept += 1;
    }
    kept
}

/// Ask the daemon behind `forwarder` for `reader`'s next batch of
/// `session_id`, after what it and `floors` have delivered, without consuming
/// it ([`QueueWrite::Peek`]). `Ok(None)` as for [`forward_read`].
///
/// # Errors
///
/// The daemon's refusal or failure, and a reply of the wrong shape.
pub async fn forward_peek(
    forwarder: &dyn QueueWriteForwarder,
    org_id: &str,
    session_id: &str,
    reader: &str,
    floors: &[&str],
    max_events: usize,
) -> Result<Option<crate::agent_event_queue::ReaderPeek>, QueueError> {
    let write = QueueWrite::Peek {
        org_id: org_id.to_string(),
        session_id: session_id.to_string(),
        reader: reader.to_string(),
        floors: floors.iter().map(|floor| (*floor).to_string()).collect(),
        max_events,
    };
    match crate::agent_event_queue::forwarded(forwarder, write, None).await? {
        None => Ok(None),
        Some(QueueWriteReply::Peeked { peek }) => Ok(Some(peek)),
        Some(other) => Err(crate::agent_event_queue::unexpected_reply("peek", &other)),
    }
}

/// A forwarded read's answer ([`QueueWriteReply::Read`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadAnswer {
    /// The session's lifecycle, read before the events.
    pub lifecycle: ReadLifecycle,
    /// The events after the position asked about, in id order.
    pub events: Vec<NotificationEvent>,
    /// More events were waiting past this page: ask again after the last one.
    pub more: bool,
    /// The daemon's change version, for the next request's `since_version`.
    pub version: u64,
    /// Nothing changed within the wait; nothing was read
    /// ([`QueueWriteReply::Read`]).
    pub unchanged: bool,
    /// The newest event id in the queue as read (0 when empty or unknown).
    pub latest: EventId,
}

/// Ask the daemon behind `forwarder` for the events of `session_id` after
/// `after`, holding the request up to `wait` when there are none
/// ([`QueueWrite::Read`]).
///
/// `Ok(None)` means the daemon could not serve it (none answering, or a
/// refusal that would send a writer to the file, as an older daemon's
/// `unsupported`). The caller then decides by the queue-location marker
/// (`crate::queue_location`): the file on a SQLite host, a retry on a hub
/// whose queue is in PostgreSQL.
///
/// # Errors
///
/// The daemon's refusal or failure, and a reply of the wrong shape.
pub async fn forward_read(
    forwarder: &dyn QueueWriteForwarder,
    org_id: &str,
    session_id: &str,
    after: EventId,
    since_version: Option<u64>,
    wait: std::time::Duration,
) -> Result<Option<ReadAnswer>, QueueError> {
    let write = QueueWrite::Read {
        org_id: org_id.to_string(),
        session_id: session_id.to_string(),
        after,
        wait_ms: u64::try_from(wait.min(READ_MAX_WAIT).as_millis()).unwrap_or(u64::MAX),
        since_version,
    };
    match crate::agent_event_queue::forwarded(forwarder, write, None).await? {
        None => Ok(None),
        Some(QueueWriteReply::Read {
            lifecycle,
            events,
            more,
            version,
            unchanged,
            latest,
        }) => Ok(Some(ReadAnswer {
            lifecycle,
            events,
            more,
            version,
            unchanged,
            latest,
        })),
        Some(other) => Err(crate::agent_event_queue::unexpected_reply("read", &other)),
    }
}

/// Resolve `session_id` within `org_id` through the daemon, for a reader on a
/// hub whose queue is in PostgreSQL that keeps no connection to it: a
/// [`QueueWrite::Read`] past every event, whose answer is the session's
/// lifecycle and no page. `Ok(None)` is no such session in the organization.
///
/// # Errors
///
/// The daemon did not take the read ([`RefusalKind::Unavailable`]: the
/// reader has no other route, and never falls back to the file), refused or
/// failed it, or answered with the wrong shape.
pub async fn resolve_through_daemon(
    forwarder: &dyn QueueWriteForwarder,
    org_id: &str,
    session_id: &str,
) -> Result<Option<crate::agent_session_records::ResolvedAgentSession>, QueueError> {
    use crate::agent_session_records::{ResolvedAgentSession, SessionLifecycle};
    let Some(answer) = forward_read(
        forwarder,
        org_id,
        session_id,
        EventId::MAX,
        None,
        std::time::Duration::ZERO,
    )
    .await?
    else {
        return Err(crate::agent_event_queue::no_direct_route());
    };
    let lifecycle = match answer.lifecycle {
        ReadLifecycle::NoSuchSession => return Ok(None),
        ReadLifecycle::Live => SessionLifecycle::Live,
        ReadLifecycle::Ended => SessionLifecycle::Ended,
    };
    Ok(Some(ResolvedAgentSession {
        session_id: session_id.to_string(),
        org_id: org_id.to_string(),
        status: String::new(),
        lifecycle,
    }))
}

/// The session's lifecycle, from its record in the queue's database.
async fn session_lifecycle(
    queue: &AgentEventQueue,
    org_id: &str,
    session_id: &str,
) -> Result<ReadLifecycle, QueueError> {
    use crate::agent_session_records::AgentSessionRecords as _;
    let records = crate::DatabaseAgentSessionRecords::new(queue.pool().clone());
    let resolved = records.resolve_within_org(org_id, session_id).await.map_err(|error| {
        QueueError::Daemon {
            kind: RefusalKind::Failed,
            message: format!("could not resolve the session record: {error}"),
        }
    })?;
    Ok(match resolved {
        None => ReadLifecycle::NoSuchSession,
        Some(session) if session.lifecycle.has_ended() => ReadLifecycle::Ended,
        Some(_) => ReadLifecycle::Live,
    })
}

/// One page of a forwarded read: the lifecycle, then the events after
/// `after`, capped by count and by size.
async fn read_page(
    queue: &AgentEventQueue,
    signals: &crate::queue_signal::QueueSignals,
    org_id: &str,
    session_id: &str,
    after: EventId,
) -> Result<QueueWriteReply, QueueError> {
    // Taken before the reads: a change committed after it moves the counter,
    // so a wait from this version misses nothing the answer did not hold.
    let version = signals.current_version();
    let lifecycle = match session_lifecycle(queue, org_id, session_id).await? {
        ReadLifecycle::NoSuchSession => {
            return Ok(QueueWriteReply::Read {
                lifecycle: ReadLifecycle::NoSuchSession,
                events: Vec::new(),
                more: false,
                version,
                unchanged: false,
                latest: 0,
            });
        }
        lifecycle => lifecycle,
    };
    let latest = queue.latest_id(org_id, session_id).await?;
    // One more than a page, to tell the reader whether more are waiting.
    let mut events =
        queue.read_from_limited(org_id, session_id, after, READ_MAX_EVENTS + 1).await?;
    let mut more = events.len() > READ_MAX_EVENTS;
    events.truncate(READ_MAX_EVENTS);
    let kept = within_read_bytes(&events);
    more |= kept < events.len();
    events.truncate(kept);
    Ok(QueueWriteReply::Read {
        lifecycle,
        events,
        more,
        version,
        unchanged: false,
        latest,
    })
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
            replaces: None,
            message: "database is locked".into(),
        };
        let json = serde_json::to_string(&reply).expect("serialise");
        assert_eq!(
            serde_json::from_str::<QueueWriteReply>(&json).expect("parse"),
            reply
        );
    }
}
