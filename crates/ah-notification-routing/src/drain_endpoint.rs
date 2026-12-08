// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire protocol of a **session-scoped drain endpoint** and its client
//! (`specs/Agent-Notification-Channel.md` § "The drain endpoint").
//!
//! A reader of a session's queue that runs **inside** the agent's sandbox —
//! the `native-hook` reader (`ah agent notification-hook`, milestone M4), the
//! Active Proxy's `proxy-inject` reader when the transparent-capture proxy
//! runs in the sandbox with the agent (milestone M5), TUI injection's `tui-inject`
//! reader when the recorder that hosts it runs in a sandbox (milestone M6), and
//! the session's own `ah agent notifications`, which records its presence and
//! deliveries — cannot
//! write its rows, because the sandbox denies it the daemon database write.
//! So the launcher that builds the sandbox binds a Unix socket **outside** it,
//! scoped to one session and one reader, and the reader asks it for the next
//! batch, or to record what it is about to deliver. The endpoint itself lives in `ah-cli` (`notification_drain`); this
//! module is what both sides of the socket agree on, so every reader speaks
//! the same protocol and decodes the same answer:
//!
//! - [`DrainRequest`] carries the protocol version and, for a two-phase
//!   reader, which phase it asks for ([`DrainOp`]) and the positions a claim
//!   or release moves between, or a monitor's position. `deny_unknown_fields`
//!   refuses any key that
//!   would try to choose a session, an organization, a database, a reader or a
//!   batch size: those are fixed when the endpoint is bound.
//! - [`DrainResponse`] is the batch, already marked delivered on the trusted
//!   side (the hook's single-shot drain), a batch read but not yet claimed
//!   (`peek`), the outcome of a claim or release, a monitor's recorded
//!   presence, or the reason nothing was done.
//!
//! ## Two phases for the Active Proxy note
//!
//! The hook drains in one shot: the endpoint marks the batch delivered when it
//! answers. The Active Proxy note must not lose a batch it then fails to
//! record in its audit ledger, so its endpoint speaks the same two phases as
//! its database route (`AgentEventQueue::peek_for_reader_above` and
//! `claim_unless_monitor_attached`): `peek` hands over the next batch without
//! consuming it; `claim` moves the reader's position from the position the
//! peek reported to an event id in that batch, by compare-and-set, refused
//! while the session's own monitor is attached; `release` undoes exactly the
//! last claim the endpoint granted, once, when the note could not be recorded.
//! A holder can therefore take its own session's batch, or give back the one
//! it just took, and nothing else: it cannot skip ahead past events it was not
//! shown, rewind past its own claim, or touch another reader.
//!
//! ## The monitor's presence
//!
//! The Active Proxy note and the session's own `ah agent notifications` deliver
//! into the same agent, and they keep each other from delivering one event
//! twice through rows the monitor writes (`MonitorPresence`): a heartbeat, and
//! before every write the furthest event it is about to write out, recorded
//! in the same write transaction that reads the note's position. A monitor in
//! a sandbox records them through an endpoint bound for the reader `monitor`:
//! `heartbeat` and `record_delivery` carry the position `through`,
//! `withdraw` carries nothing, and `record_delivery` answers with the note's
//! position from that transaction ([`DrainResponse::MonitorRecorded`]). The
//! trusted side bounds the position by the session's newest event, so a
//! holder cannot mark events delivered that do not exist yet.
//!
//! ## The monitor's stream
//!
//! Every sandbox hides the daemon database from the agent
//! (`specs/Sensitive-Data-Sources.md` § "The sandbox removes every other
//! path"), so a session's own monitor inside one cannot read its queue there
//! either. It reads through the same monitor endpoint: `read` carries the
//! position `through` it has written out and is answered with the session's
//! events after it, at most [`MAX_EVENTS_PER_MONITOR_READ`], and whether the
//! session had ended when the read began ([`DrainResponse::MonitorEvents`]).
//! The lifecycle is read before the events, as the database route reads it, so
//! a monitor that sees `ended` with nothing `remaining` has seen every event
//! appended before the end. A read consumes nothing: the monitor still records
//! each delivery before it writes it out.
//! - [`request_drain`] is the bounded client exchange.
//! - [`notice_of`] is the one projection of a queued event into the
//!   [`AgentNotice`] every reader renders.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::notification_notice::{AgentNotice, NoticeTrust, SupersessionKind};
use serde::{Deserialize, Serialize};

use crate::agent_event::NotificationEvent;
use crate::model::Trust;

/// The session a drain endpoint handed down by an enclosing launcher is
/// scoped to (`ah sandbox --session-id`). A launch reuses a handed-down
/// endpoint only for a session of exactly this id; for any other the endpoint
/// would drain the wrong queue, so it is ignored.
pub const ENV_NOTIFICATION_DRAIN_SESSION_ID: &str = "AH_NOTIFICATION_DRAIN_SESSION_ID";

/// The socket of a `tui-inject` drain endpoint an enclosing launcher bound
/// outside the sandbox (milestone M6): a recorder running inside that sandbox,
/// which types its session's events into its agent, claims them through it
/// instead of advancing its cursor in a database the sandbox makes read-only.
/// Scoped by [`ENV_NOTIFICATION_DRAIN_SESSION_ID`]; a recorder uses it only for
/// exactly its own session.
pub const ENV_NOTIFICATION_TUI_DRAIN_SOCKET: &str = "AH_NOTIFICATION_TUI_DRAIN_SOCKET";

/// The wire version. A request that does not carry exactly this is refused
/// rather than interpreted.
pub const PROTOCOL_VERSION: u32 = 1;

/// The most a request may be. A request is one small JSON object, so anything
/// larger is a mistake or an attempt to make the trusted side buffer for an
/// untrusted peer.
pub const MAX_REQUEST_BYTES: u64 = 4 * 1024;

/// The most an answer may be, as read by a client. A batch of events with
/// their summaries fits in a small fraction of this; the bound keeps a
/// confused endpoint from making the client buffer without limit.
pub const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// How long a peer that has connected has to send its request line. A client
/// writes its request immediately after connecting, so anything near this is
/// a peer that is not going to send one.
pub const REQUEST_READ_DEADLINE: Duration = Duration::from_secs(10);

/// The longest a client waits for the endpoint, end to end. A hook runs in the
/// agent's tool loop, the proxy holds a response open while it asks, and a
/// monitor asks before it writes, so none may stall on a wedged endpoint; past
/// this bound the client delivers nothing and the events wait.
pub const CLIENT_DEADLINE: Duration = Duration::from_secs(10);

/// The most events one monitor `read` answers with (module docs, "The
/// monitor's stream"); the rest are reported as `remaining` and read next.
/// Keeps an answer well inside [`MAX_RESPONSE_BYTES`] however long the queue
/// grew while no monitor read it.
pub const MAX_EVENTS_PER_MONITOR_READ: usize = 256;

/// The longest a monitor's [`DrainOp::Wait`] is held, well inside
/// [`CLIENT_DEADLINE`] and the endpoint's request deadline: a wait that ends
/// with nothing written is answered and asked again.
pub const MAX_WAIT: Duration = Duration::from_secs(8);

/// One request: "the next batch, please". Nothing in it can choose a queue.
///
/// `deny_unknown_fields` is load-bearing: the fields a holder of the endpoint
/// may *not* set — session, organization, database, reader, limit — are absent
/// by construction, and refusing an unknown key keeps a future addition from
/// being silently accepted by an older endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrainRequest {
    /// Must equal [`PROTOCOL_VERSION`].
    pub protocol: u32,
    /// The phase a two-phase reader asks for; absent for the hook's
    /// single-shot drain, which is the whole request `{"protocol":1}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<DrainOp>,
    /// The position a claim or release moves from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// The position a claim or release moves to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    /// For a monitor's [`DrainOp::Heartbeat`] and [`DrainOp::RecordDelivery`]:
    /// the furthest event the monitor has written out, or is about to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<u64>,
    /// For a monitor's [`DrainOp::Wait`]: the version of the session's queue
    /// the monitor last saw (`queue_signal`); the wait returns at once when
    /// the queue is past it. An endpoint that predates the wait refuses the
    /// unknown field, which is how the monitor learns to poll instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// For a monitor's [`DrainOp::Wait`]: the longest to hold it, in
    /// milliseconds (at most [`MAX_WAIT`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ms: Option<u64>,
}

/// The phases of a two-phase drain (module docs, "Two phases"), and the
/// presence phases of a session's own monitor (module docs, "The monitor's
/// presence").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrainOp {
    /// Hand over the next batch without consuming it.
    Peek,
    /// Take the peeked batch: move the position `from` → `to`.
    Claim,
    /// Give back the last claim: move the position `from` → `to` (back).
    Release,
    /// The session's own monitor is alive, having written out events
    /// `through` (`MonitorPresence::heartbeat`).
    Heartbeat,
    /// The session's own monitor is about to write out events `through`;
    /// answered with how far the Active Proxy note has delivered, read in the
    /// same write transaction (`MonitorPresence::record_delivery`).
    RecordDelivery,
    /// The session's own monitor exits (`MonitorPresence::withdraw`).
    Withdraw,
    /// The session's own monitor reads the events after `through`, and
    /// whether the session has ended (module docs, "The monitor's stream").
    /// Consumes nothing.
    Read,
    /// The session's own monitor waits for the queue to change past
    /// `version`, at most `max_ms` (RA-M7a; `specs/Auto-Daemonization.md`
    /// R9). Received, it records the monitor alive at `through`, as a
    /// heartbeat would: a monitor that holds waits needs no heartbeat timer.
    /// Only a host that sees the session's writes serves it (the daemon);
    /// another refuses it, and the monitor polls.
    Wait,
}

impl DrainRequest {
    /// The single-shot drain this build speaks: `{"protocol":1}`.
    #[must_use]
    pub fn current() -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            op: None,
            from: None,
            to: None,
            through: None,
            version: None,
            max_ms: None,
        }
    }

    /// A two-phase request.
    #[must_use]
    pub fn phase(op: DrainOp, from: Option<u64>, to: Option<u64>) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            op: Some(op),
            from,
            to,
            through: None,
            version: None,
            max_ms: None,
        }
    }

    /// A monitor-presence request: [`DrainOp::Heartbeat`] or
    /// [`DrainOp::RecordDelivery`] with the position `through`, or
    /// [`DrainOp::Withdraw`] with none, or a [`DrainOp::Read`] of the events
    /// after `through`.
    #[must_use]
    pub fn monitor(op: DrainOp, through: Option<u64>) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            op: Some(op),
            from: None,
            to: None,
            through,
            version: None,
            max_ms: None,
        }
    }

    /// A monitor's [`DrainOp::Wait`]: alive at `through`, waiting for the
    /// queue to change past `version`, at most `max` (capped at
    /// [`MAX_WAIT`]).
    #[must_use]
    pub fn wait(through: u64, version: u64, max: Duration) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            op: Some(DrainOp::Wait),
            from: None,
            to: None,
            through: Some(through),
            version: Some(version),
            max_ms: Some(max.min(MAX_WAIT).as_millis() as u64),
        }
    }

    /// A waiter's wait (`tui-inject` on the daemon's route): wait for the
    /// session's queue to change past `version`, at most `max` (capped at
    /// [`MAX_WAIT`]), naming no position and recording nothing.
    #[must_use]
    pub fn watch(version: u64, max: Duration) -> Self {
        Self {
            through: None,
            ..Self::wait(0, version, max)
        }
    }
}

/// What a claim did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimAnswer {
    /// The batch is the claimant's.
    Claimed,
    /// The position had moved; nothing was claimed.
    Lost,
    /// The session's own monitor is attached and delivers; nothing was
    /// claimed.
    MonitorAttached,
}

/// What the endpoint answers. One JSON object, one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum DrainResponse {
    /// The batch handed to this request; it is already marked delivered.
    Drained {
        /// The session the endpoint is scoped to, for the client's own log.
        session_id: String,
        /// The events, oldest first, at most the endpoint's batch bound.
        notices: Vec<AgentNotice>,
        /// How many further events wait for the next drain.
        remaining: usize,
    },
    /// A two-phase peek: the next batch, **not** consumed, read from the
    /// reader's position `cursor` (the `from` of the claim that takes it).
    Peeked {
        /// The session the endpoint is scoped to.
        session_id: String,
        /// The reader's position the batch was read from.
        cursor: u64,
        /// Where the batch starts: after the reader's position and what the
        /// session's own monitor delivered.
        start: u64,
        /// The events, oldest first.
        notices: Vec<AgentNotice>,
        /// How many further events wait beyond this batch.
        remaining: usize,
    },
    /// What a claim did.
    Claimed {
        /// The outcome.
        outcome: ClaimAnswer,
    },
    /// Whether a release moved the position back.
    Released {
        /// `true` when the last claim was given back.
        released: bool,
    },
    /// A monitor's delivery was recorded; how far the session's Active Proxy
    /// note (`proxy-inject`) had delivered when it was, read in the same
    /// write transaction. The monitor writes only events past it.
    MonitorRecorded {
        /// The `proxy-inject` reader's position.
        note_position: u64,
    },
    /// A monitor's heartbeat or withdrawal was recorded.
    Acknowledged,
    /// A monitor's wait ended: the queue changed past the version it named,
    /// or the wait's bound passed (`changed` is false; nothing was read).
    Waited {
        /// Whether the session's queue changed (or the session ended).
        changed: bool,
        /// The version to wait from next.
        version: u64,
    },
    /// A monitor's read: the session's events after the position it asked
    /// from, oldest first, in the queue's own event shape (the monitor writes
    /// them out as they are).
    MonitorEvents {
        /// The session the endpoint is scoped to.
        session_id: String,
        /// Whether the session had ended when the read began, before its
        /// events were read.
        ended: bool,
        /// The events, at most [`MAX_EVENTS_PER_MONITOR_READ`].
        events: Vec<NotificationEvent>,
        /// How many further events wait beyond these.
        remaining: usize,
    },
    /// The request was not served, and why. Nothing was drained.
    Refused {
        /// The substrate's reason, for the client's log.
        reason: String,
    },
}

/// Why a client could not get an answer from its endpoint.
#[derive(Debug, thiserror::Error)]
pub enum DrainClientError {
    /// Nothing is listening at the path (the launch that bound it is gone, or
    /// the path is not reachable from here). Nothing was drained, so the
    /// caller may take another route.
    #[error("could not reach the notification drain endpoint at {socket}: {source}")]
    Unreachable {
        /// The endpoint's path.
        socket: PathBuf,
        /// The connect error.
        source: std::io::Error,
    },
    /// The endpoint was reached but the exchange failed or timed out. The
    /// endpoint may have drained a batch, so the caller must not retry by
    /// another route in the same run.
    #[error("the notification drain endpoint at {socket} did not answer: {reason}")]
    Exchange {
        /// The endpoint's path.
        socket: PathBuf,
        /// What went wrong.
        reason: String,
    },
}

/// Ask the endpoint at `socket` for the next batch, bounded by
/// [`CLIENT_DEADLINE`].
///
/// # Errors
///
/// [`DrainClientError::Unreachable`] when the connect fails;
/// [`DrainClientError::Exchange`] for anything after a successful connect. A
/// [`DrainResponse::Refused`] is a response, not an error.
#[cfg(unix)]
pub async fn request_drain(socket: &Path) -> Result<DrainResponse, DrainClientError> {
    exchange(socket, &DrainRequest::current()).await
}

/// Send one `request` to the endpoint at `socket` and read its answer,
/// bounded by [`CLIENT_DEADLINE`].
///
/// # Errors
///
/// As [`request_drain`].
#[cfg(unix)]
pub async fn exchange(
    socket: &Path,
    request: &DrainRequest,
) -> Result<DrainResponse, DrainClientError> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let failed = |reason: String| DrainClientError::Exchange {
        socket: socket.to_path_buf(),
        reason,
    };
    let stream = match tokio::time::timeout(
        CLIENT_DEADLINE,
        tokio::net::UnixStream::connect(socket),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(source)) => {
            return Err(DrainClientError::Unreachable {
                socket: socket.to_path_buf(),
                source,
            });
        }
        Err(_) => {
            return Err(DrainClientError::Unreachable {
                socket: socket.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("connect did not complete within {CLIENT_DEADLINE:?}"),
                ),
            });
        }
    };
    let conversation = async {
        let (reader, mut writer) = stream.into_split();
        let mut encoded = serde_json::to_string(request)
            .map_err(|error| format!("encode the request: {error}"))?;
        encoded.push('\n');
        writer
            .write_all(encoded.as_bytes())
            .await
            .map_err(|error| format!("send the request: {error}"))?;
        writer
            .shutdown()
            .await
            .map_err(|error| format!("close the request half: {error}"))?;
        let mut line = String::new();
        BufReader::new(reader.take(MAX_RESPONSE_BYTES))
            .read_line(&mut line)
            .await
            .map_err(|error| format!("read the answer: {error}"))?;
        // The answer may carry event text, which is never logged; the parse
        // error names only the position and the expectation.
        serde_json::from_str::<DrainResponse>(line.trim()).map_err(|error| {
            format!(
                "the answer ({} bytes) was not one drain response: {error}",
                line.len()
            )
        })
    };
    match tokio::time::timeout(CLIENT_DEADLINE, conversation).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(reason)) => Err(failed(reason)),
        Err(_) => Err(failed(format!("no answer within {CLIENT_DEADLINE:?}"))),
    }
}

/// The non-Unix stand-in: nothing binds an endpoint there, so a bound path can
/// only be unreachable.
#[cfg(not(unix))]
pub async fn request_drain(socket: &Path) -> Result<DrainResponse, DrainClientError> {
    exchange(socket, &DrainRequest::current()).await
}

/// The non-Unix stand-in of [`exchange`].
#[cfg(not(unix))]
pub async fn exchange(
    socket: &Path,
    _request: &DrainRequest,
) -> Result<DrainResponse, DrainClientError> {
    Err(DrainClientError::Unreachable {
        socket: socket.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this platform has no Unix sockets, so no drain endpoint can be bound or reached",
        ),
    })
}

/// The projection of one queued event every reader renders.
#[must_use]
pub fn notice_of(event: &NotificationEvent) -> AgentNotice {
    AgentNotice {
        id: event.id,
        kind: event.kind.as_str().to_string(),
        severity: event.severity.as_str().to_string(),
        source: event.source.clone(),
        summary: event.summary.clone(),
        follow_up: event.follow_up.clone(),
        trust: match event.trust {
            Trust::Substrate => NoticeTrust::Substrate,
            Trust::External => NoticeTrust::External,
        },
        retracted: event.retracted,
        supersedes: event.supersedes,
        // Only a replacement says so on this wire. A retraction goes without
        // `supersession` — the shape it has had since retraction events
        // existed, which a client reads as a retraction
        // (`SupersessionKind::of_recorded`) — because `AgentNotice` refuses
        // unknown keys: an `ah agent notification-hook` that predates the
        // field would refuse the whole batch, which the hook's single-shot
        // drain has already marked delivered. A replacement has no older shape
        // to keep.
        supersession: event.supersession.filter(|kind| *kind == SupersessionKind::Replacement),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_event::{EventKind, EventSeverity};
    use crate::agent_event_queue::RETRACTION_SOURCE;
    use chrono::Utc;

    /// [`AgentNotice`] as a client that predates `supersession` decodes it:
    /// the same keys without that one, and an unknown key refused.
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)] // Only whether it decodes matters.
    struct PreSupersessionNotice {
        id: u64,
        kind: String,
        severity: String,
        source: String,
        summary: String,
        follow_up: Option<String>,
        trust: NoticeTrust,
        retracted: bool,
        supersedes: Option<u64>,
    }

    fn event(
        id: u64,
        source: &str,
        supersedes: Option<u64>,
        supersession: Option<SupersessionKind>,
    ) -> NotificationEvent {
        NotificationEvent {
            id,
            ts: Utc::now(),
            kind: EventKind::new("process.timeout").expect("kind"),
            severity: EventSeverity::Warning,
            source: source.to_string(),
            summary: format!("event {id}"),
            follow_up: None,
            trust: Trust::Substrate,
            correlation_id: None,
            retracted: false,
            supersedes,
            supersession,
            status: None,
            resumable: None,
        }
    }

    /// A drain endpoint and the hook that reads it are the same `ah` only
    /// until the binary is replaced under a running session. An ordinary
    /// notice and a retraction keep the wire shape a hook that predates
    /// `supersession` decodes — it refuses unknown keys, and the batch it
    /// would refuse is already marked delivered — while a newer client still
    /// reads the retraction as one; a replacement says it is one.
    #[test]
    fn test_a_drained_retraction_keeps_the_wire_an_older_hook_reads() {
        let ordinary = notice_of(&event(1, "executor:builder-02", None, None));
        let retraction = notice_of(&event(
            3,
            RETRACTION_SOURCE,
            Some(2),
            Some(SupersessionKind::Retraction),
        ));
        let replacement = notice_of(&event(
            4,
            "executor:builder-02",
            Some(1),
            Some(SupersessionKind::Replacement),
        ));

        for (what, notice) in [
            ("an ordinary notice", &ordinary),
            ("a retraction", &retraction),
        ] {
            let json = serde_json::to_value(notice).expect("serialize");
            assert!(
                json.get("supersession").is_none(),
                "{what} keeps the older wire shape: {json}"
            );
            if let Err(error) = serde_json::from_value::<PreSupersessionNotice>(json.clone()) {
                panic!("an older hook decodes {what}: {error}: {json}");
            }
        }
        assert_eq!(
            retraction.superseded(),
            Some((2, SupersessionKind::Retraction))
        );

        let json = serde_json::to_value(&replacement).expect("serialize");
        assert_eq!(json["supersession"], serde_json::json!("replacement"));
        let read: AgentNotice = serde_json::from_value(json).expect("a newer client reads it");
        assert_eq!(read.superseded(), Some((1, SupersessionKind::Replacement)));
    }
}
