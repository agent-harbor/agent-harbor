// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client side of an acknowledged command on a recorder's session socket.
//!
//! A recorder's follower socket (the session socket,
//! `AH_CMDTRACE_SESSION_SOCKET`) obeys `InjectInput`, `Signal`, `PtyResize` and
//! `DeliverQuestionAnswer` only from a connection the kernel attests runs
//! outside every sandbox (`specs/Auto-Daemonization.md`, the session socket's
//! steering rule; [`crate::recorder_control::authorize_steering`]). The
//! recorder attests a connection when it accepts it, and on macOS it needs the
//! peer's pid for that, which the kernel no longer reports once the peer has
//! closed (`getsockopt(LOCAL_PEEREPID)` fails with `ENOTCONN`). A client that
//! wrote a frame and closed before the recorder accepted it was therefore
//! refused, and its frame dropped without a trace.
//!
//! A command-only client uses [`send_acknowledged`] instead: it writes its
//! frames, asks for an acknowledgement
//! ([`TaskManagerMessage::SessionControlAckRequest`]) and keeps the connection
//! until the recorder's [`TaskManagerMessage::SessionControlAck`] says whether
//! the frames were applied. The client is still connected when the recorder
//! accepts and attests it, so the attestation stays fail-closed and still
//! succeeds.
//!
//! Every wait is bounded. A recorder that predates acknowledgements answers in
//! one of two ways, and neither costs the whole timeout:
//!
//! - the PTY recorder (`ah agent record`) cannot decode the request and closes
//!   the connection; it had accepted (and attested) the client while it was
//!   connected, so it obeyed the frames, but nothing confirms it;
//! - the passthrough recorder answers the [`TaskManagerMessage::PassthroughPing`]
//!   sent just before the request, but never the request, and keeps the
//!   connection open; the acknowledgement of a recorder that knows it follows
//!   the pong at once, so a short grace after the pong ends the wait.

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::task_manager_wire::{
    SESSION_CONTROL_APPLIED, SESSION_CONTROL_REFUSED, SessionControlAckPayload, TaskManagerMessage,
};

/// How long [`send_acknowledged`] waits for an acknowledgement by default.
/// Generous: the recorder may be slow to accept on a loaded host, and the wait
/// ends as soon as the answer arrives.
pub const SESSION_CONTROL_ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the acknowledgement may lag behind the pong of the ping sent just
/// before the request. A recorder that knows the request answers both through
/// the same per-connection queue, in order, so the acknowledgement follows the
/// pong immediately; one that does not never sends it.
pub const SESSION_CONTROL_LEGACY_GRACE: Duration = Duration::from_millis(250);

/// What became of the frames [`send_acknowledged`] sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionControlOutcome {
    /// The recorder attested the connection and handed every frame to the
    /// session.
    Applied,
    /// The recorder did not let this connection steer the session; the frames
    /// were dropped. The text is the recorder's reason.
    Refused(String),
    /// The connection may steer, but at least one frame was not applied (an
    /// invalid resize, a frame this recorder does not take over its session
    /// socket, a recorder whose session loop has gone). The text says which.
    NotApplied(String),
    /// Nothing confirms what became of the frames: the recorder predates
    /// acknowledgements, or did not answer in time.
    Unconfirmed(UnconfirmedReason),
}

/// Why a [`SessionControlOutcome::Unconfirmed`] outcome is not confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnconfirmedReason {
    /// The recorder closed the connection without acknowledging (a PTY recorder
    /// that predates acknowledgements does so on the request it cannot
    /// decode).
    ClosedWithoutAck,
    /// The recorder answered the ping but not the request: it predates
    /// acknowledgements (a passthrough recorder).
    PredatesAcks,
    /// No answer within the timeout.
    TimedOut,
}

impl std::fmt::Display for UnconfirmedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ClosedWithoutAck => {
                "the recorder closed the connection without acknowledging (it predates acknowledgements)"
            }
            Self::PredatesAcks => "the recorder does not acknowledge session-socket commands",
            Self::TimedOut => "the recorder did not acknowledge in time",
        })
    }
}

impl SessionControlOutcome {
    fn from_ack(payload: &SessionControlAckPayload) -> Self {
        let reason = String::from_utf8_lossy(&payload.reason).into_owned();
        match payload.verdict {
            SESSION_CONTROL_APPLIED => Self::Applied,
            SESSION_CONTROL_REFUSED => Self::Refused(reason),
            _ => Self::NotApplied(reason),
        }
    }

    /// `Err` for an outcome that says the frames were dropped
    /// ([`Self::Refused`], [`Self::NotApplied`]); `Ok` otherwise, carrying the
    /// outcome so the caller can log an [`Self::Unconfirmed`] one.
    pub fn into_result(self) -> Result<Self, SessionControlRejected> {
        match self {
            Self::Refused(reason) => Err(SessionControlRejected::Refused(reason)),
            Self::NotApplied(reason) => Err(SessionControlRejected::NotApplied(reason)),
            other => Ok(other),
        }
    }
}

/// The recorder said it dropped the frames.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SessionControlRejected {
    #[error("the recorder refused the session-socket command: {0}")]
    Refused(String),
    #[error("the recorder did not apply the session-socket command: {0}")]
    NotApplied(String),
}

/// A fresh request id. Ids only pair a request with its answer on one
/// connection, so a process-wide counter is enough.
fn next_request_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The bytes a command-only client writes: its frames, the ping and the
/// acknowledgement request.
fn request_bytes(frames: &[TaskManagerMessage], id: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    for frame in frames {
        bytes.extend(frame.to_length_prefixed_bytes());
    }
    bytes.extend(TaskManagerMessage::PassthroughPing(id).to_length_prefixed_bytes());
    bytes.extend(TaskManagerMessage::SessionControlAckRequest(id).to_length_prefixed_bytes());
    bytes
}

/// What one frame read from the recorder means for the wait.
enum Step {
    Done(SessionControlOutcome),
    Pong,
    Continue,
}

fn classify(frame: TaskManagerMessage, id: u64) -> Step {
    match frame {
        TaskManagerMessage::SessionControlAck(payload) if payload.id == id => {
            Step::Done(SessionControlOutcome::from_ack(&payload))
        }
        TaskManagerMessage::PassthroughPong(pong) if pong == id => Step::Pong,
        // Backlog, live output and anything else the recorder sends a
        // follower: not ours to interpret.
        _ => Step::Continue,
    }
}

/// Read one length-prefixed frame from the recorder. `Ok(None)` for a whole
/// frame this build cannot decode (the stream stays aligned); `Err` at the end
/// of the stream or for a declared length above
/// [`crate::task_manager_wire::MAX_TASK_MANAGER_FRAME_BYTES`], whose payload is
/// left unread. Unlike [`TaskManagerMessage::read_from`], it tells those two
/// failures apart, so the caller never reads on from a misaligned stream.
async fn read_answer_frame<S>(stream: &mut S) -> std::io::Result<Option<TaskManagerMessage>>
where
    S: AsyncRead + Unpin,
{
    use ssz::Decode as _;
    let mut len = [0u8; 4];
    stream.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > crate::task_manager_wire::MAX_TASK_MANAGER_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "oversized session-socket frame",
        ));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    Ok(TaskManagerMessage::from_ssz_bytes(&payload).ok())
}

/// Send `frames` over `stream`, a fresh connection to a recorder's session
/// socket, and keep it until the recorder acknowledges them, it closes the
/// connection, or `timeout` passes. The caller drops `stream` afterwards.
///
/// `Err` only when the frames could not be written; what became of written
/// frames is the [`SessionControlOutcome`].
pub async fn send_acknowledged<S>(
    stream: &mut S,
    frames: &[TaskManagerMessage],
    timeout: Duration,
) -> std::io::Result<SessionControlOutcome>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let id = next_request_id();
    let deadline = tokio::time::Instant::now() + timeout;
    let bytes = request_bytes(frames, id);
    tokio::time::timeout_at(deadline, async {
        stream.write_all(&bytes).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the recorder did not take the session-socket command in time",
        )
    })??;

    let mut wait_until = deadline;
    let mut ponged = false;
    loop {
        match tokio::time::timeout_at(wait_until, read_answer_frame(stream)).await {
            Err(_) if ponged => {
                return Ok(SessionControlOutcome::Unconfirmed(
                    UnconfirmedReason::PredatesAcks,
                ));
            }
            Err(_) => {
                return Ok(SessionControlOutcome::Unconfirmed(
                    UnconfirmedReason::TimedOut,
                ));
            }
            // A frame of a later build this one cannot decode; its bytes were
            // consumed whole, so the stream stays aligned.
            Ok(Ok(None)) => continue,
            // The end of the stream, or a length this build refuses: an
            // oversized declaration leaves its payload unread, so the stream is
            // no longer aligned and nothing after it can be trusted.
            Ok(Err(_)) => {
                return Ok(SessionControlOutcome::Unconfirmed(
                    UnconfirmedReason::ClosedWithoutAck,
                ));
            }
            Ok(Ok(Some(frame))) => match classify(frame, id) {
                Step::Done(outcome) => return Ok(outcome),
                Step::Pong => {
                    ponged = true;
                    let grace = tokio::time::Instant::now() + SESSION_CONTROL_LEGACY_GRACE;
                    wait_until = wait_until.min(grace);
                }
                Step::Continue => {}
            },
        }
    }
}

/// [`send_acknowledged`] for a blocking stream, for callers with no async
/// runtime at hand (a `Drop` implementation). `stream` must have read and
/// write timeouts set, or a recorder that never answers (or never reads)
/// blocks this until `timeout` can no longer be checked; the caller sets them
/// to at most `timeout`.
pub fn send_acknowledged_blocking<S>(
    stream: &mut S,
    frames: &[TaskManagerMessage],
    timeout: Duration,
) -> std::io::Result<SessionControlOutcome>
where
    S: std::io::Read + std::io::Write,
{
    use ssz::Decode as _;
    let id = next_request_id();
    let started = std::time::Instant::now();
    stream.write_all(&request_bytes(frames, id))?;
    stream.flush()?;

    let mut wait = timeout;
    let mut ponged = false;
    loop {
        if started.elapsed() >= wait {
            return Ok(SessionControlOutcome::Unconfirmed(if ponged {
                UnconfirmedReason::PredatesAcks
            } else {
                UnconfirmedReason::TimedOut
            }));
        }
        let mut len = [0u8; 4];
        let read = stream.read_exact(&mut len).and_then(|()| {
            let len = u32::from_le_bytes(len) as usize;
            if len > crate::task_manager_wire::MAX_TASK_MANAGER_FRAME_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "oversized session-socket frame",
                ));
            }
            let mut payload = vec![0u8; len];
            stream.read_exact(&mut payload)?;
            Ok(payload)
        });
        let payload = match read {
            Ok(payload) => payload,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                // The read timeout fired. A partial frame may have been
                // consumed, so the stream is no longer aligned: stop here.
                return Ok(SessionControlOutcome::Unconfirmed(if ponged {
                    UnconfirmedReason::PredatesAcks
                } else {
                    UnconfirmedReason::TimedOut
                }));
            }
            Err(_) => {
                return Ok(SessionControlOutcome::Unconfirmed(
                    UnconfirmedReason::ClosedWithoutAck,
                ));
            }
        };
        let Ok(frame) = TaskManagerMessage::from_ssz_bytes(&payload) else {
            continue;
        };
        match classify(frame, id) {
            Step::Done(outcome) => return Ok(outcome),
            Step::Pong => {
                ponged = true;
                wait = wait.min(started.elapsed() + SESSION_CONTROL_LEGACY_GRACE);
            }
            Step::Continue => {}
        }
    }
}

// The peers here are scripted: each plays one recorder behaviour the client
// must handle, by writing the exact frames that recorder writes. The current
// recorders produce only the acknowledged behaviours, and their tests
// (`ah-tui`'s `record/session_socket_tests.rs`, `ah-recorder`'s
// `serve_follower_duplex.rs`) drive this client against them; the recorders
// that predate acknowledgements cannot be built from this tree, so their
// answers (a close on an undecodable request, a pong and silence) are
// reproduced byte for byte instead.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_manager_wire::{SESSION_CONTROL_NOT_APPLIED, SessionControlAckPayload};
    use tokio::io::{AsyncReadExt, DuplexStream, duplex};

    /// Read the client's request off `server`: its frames, then the ping and
    /// the acknowledgement request with the same id. Returns the frames and id.
    async fn read_request(server: &mut DuplexStream) -> (Vec<TaskManagerMessage>, u64) {
        let mut frames = Vec::new();
        loop {
            match TaskManagerMessage::read_from(server).await.expect("read request") {
                TaskManagerMessage::PassthroughPing(ping) => {
                    let request = TaskManagerMessage::read_from(server).await.expect("request");
                    assert_eq!(request, TaskManagerMessage::SessionControlAckRequest(ping));
                    return (frames, ping);
                }
                frame => frames.push(frame),
            }
        }
    }

    async fn answer(server: &mut DuplexStream, message: TaskManagerMessage) {
        message.write_to(server).await.expect("answer");
    }

    #[tokio::test]
    async fn an_applied_answer_after_output_and_a_foreign_id_is_applied() {
        let (mut client, mut server) = duplex(64 * 1024);
        let peer = tokio::spawn(async move {
            let (frames, id) = read_request(&mut server).await;
            assert_eq!(frames, vec![TaskManagerMessage::Signal(15)]);
            // Backlog and live output come first, and an answer to someone
            // else's request (impossible on one connection, but harmless).
            answer(&mut server, TaskManagerMessage::BacklogFloor(0)).await;
            answer(&mut server, TaskManagerMessage::PtyData(b"output".to_vec())).await;
            answer(
                &mut server,
                TaskManagerMessage::SessionControlAck(SessionControlAckPayload::new(
                    id + 1000,
                    SESSION_CONTROL_REFUSED,
                    "not yours",
                )),
            )
            .await;
            answer(
                &mut server,
                TaskManagerMessage::SessionControlAck(SessionControlAckPayload::new(
                    id,
                    SESSION_CONTROL_APPLIED,
                    "",
                )),
            )
            .await;
            server
        });
        let outcome = send_acknowledged(
            &mut client,
            &[TaskManagerMessage::Signal(15)],
            Duration::from_secs(5),
        )
        .await
        .expect("send");
        assert_eq!(outcome, SessionControlOutcome::Applied);
        drop(peer.await.expect("peer"));
    }

    #[tokio::test]
    async fn refused_and_not_applied_answers_are_errors_with_the_reason() {
        for (verdict, expected) in [
            (
                SESSION_CONTROL_REFUSED,
                SessionControlRejected::Refused("sandboxed".into()),
            ),
            (
                SESSION_CONTROL_NOT_APPLIED,
                SessionControlRejected::NotApplied("sandboxed".into()),
            ),
            // A verdict this build does not know is not taken as applied.
            (77, SessionControlRejected::NotApplied("sandboxed".into())),
        ] {
            let (mut client, mut server) = duplex(64 * 1024);
            let peer = tokio::spawn(async move {
                let (_, id) = read_request(&mut server).await;
                answer(
                    &mut server,
                    TaskManagerMessage::SessionControlAck(SessionControlAckPayload::new(
                        id,
                        verdict,
                        "sandboxed",
                    )),
                )
                .await;
                server
            });
            let outcome = send_acknowledged(
                &mut client,
                &[TaskManagerMessage::InjectInput(b"x".to_vec())],
                Duration::from_secs(5),
            )
            .await
            .expect("send");
            assert_eq!(outcome.into_result(), Err(expected));
            drop(peer.await.expect("peer"));
        }
    }

    /// The PTY recorder that predates acknowledgements fails to decode the
    /// request and closes the connection.
    #[tokio::test]
    async fn a_close_without_an_answer_is_unconfirmed_at_once() {
        let (mut client, mut server) = duplex(64 * 1024);
        let peer = tokio::spawn(async move {
            let _ = read_request(&mut server).await;
            answer(
                &mut server,
                TaskManagerMessage::PtyData(b"backlog".to_vec()),
            )
            .await;
            drop(server);
        });
        let started = std::time::Instant::now();
        let outcome = send_acknowledged(
            &mut client,
            &[TaskManagerMessage::Signal(9)],
            Duration::from_secs(30),
        )
        .await
        .expect("send");
        assert_eq!(
            outcome,
            SessionControlOutcome::Unconfirmed(UnconfirmedReason::ClosedWithoutAck)
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited for the timeout"
        );
        assert!(outcome.into_result().is_ok());
        peer.await.expect("peer");
    }

    /// The passthrough recorder that predates acknowledgements answers the
    /// ping, then nothing, and keeps the connection: the wait ends after the
    /// grace, not the timeout.
    #[tokio::test]
    async fn a_pong_without_an_answer_ends_the_wait_after_the_grace() {
        let (mut client, mut server) = duplex(64 * 1024);
        let peer = tokio::spawn(async move {
            let (_, id) = read_request(&mut server).await;
            answer(&mut server, TaskManagerMessage::PassthroughPong(id)).await;
            // Stay connected, silent, and keep reading.
            let mut sink = Vec::new();
            let _ = server.read_to_end(&mut sink).await;
        });
        let started = std::time::Instant::now();
        let outcome = send_acknowledged(
            &mut client,
            &[TaskManagerMessage::InjectInput(b"x".to_vec())],
            Duration::from_secs(30),
        )
        .await
        .expect("send");
        assert_eq!(
            outcome,
            SessionControlOutcome::Unconfirmed(UnconfirmedReason::PredatesAcks)
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited for the timeout"
        );
        drop(client);
        peer.await.expect("peer");
    }

    #[tokio::test]
    async fn a_silent_recorder_times_out() {
        let (mut client, mut server) = duplex(64 * 1024);
        let peer = tokio::spawn(async move {
            let mut sink = Vec::new();
            let _ = server.read_to_end(&mut sink).await;
        });
        let outcome = send_acknowledged(
            &mut client,
            &[TaskManagerMessage::Signal(15)],
            Duration::from_millis(200),
        )
        .await
        .expect("send");
        assert_eq!(
            outcome,
            SessionControlOutcome::Unconfirmed(UnconfirmedReason::TimedOut)
        );
        drop(client);
        peer.await.expect("peer");
    }

    /// The blocking client reads the same answers over a real socket pair.
    #[cfg(unix)]
    #[test]
    fn the_blocking_client_reads_the_answer_and_times_out_on_silence() {
        use std::os::unix::net::UnixStream;
        let (mut client, server) = UnixStream::pair().expect("socketpair");
        client.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
        let peer = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                server.set_nonblocking(true).expect("nonblocking");
                let mut server = tokio::net::UnixStream::from_std(server).expect("tokio stream");
                let mut frames = Vec::new();
                let id = loop {
                    match TaskManagerMessage::read_from(&mut server).await.expect("read") {
                        TaskManagerMessage::SessionControlAckRequest(id) => break id,
                        frame => frames.push(frame),
                    }
                };
                TaskManagerMessage::PtyData(vec![1; 100_000])
                    .write_to(&mut server)
                    .await
                    .expect("output");
                TaskManagerMessage::SessionControlAck(SessionControlAckPayload::new(
                    id,
                    SESSION_CONTROL_APPLIED,
                    "",
                ))
                .write_to(&mut server)
                .await
                .expect("answer");
                frames
            })
        });
        let outcome = send_acknowledged_blocking(
            &mut client,
            &[TaskManagerMessage::Signal(9)],
            Duration::from_secs(5),
        )
        .expect("send");
        assert_eq!(outcome, SessionControlOutcome::Applied);
        let frames = peer.join().expect("peer");
        assert_eq!(frames[0], TaskManagerMessage::Signal(9));

        let (mut client, _silent) = UnixStream::pair().expect("socketpair");
        client.set_read_timeout(Some(Duration::from_millis(200))).expect("timeout");
        let outcome = send_acknowledged_blocking(
            &mut client,
            &[TaskManagerMessage::Signal(9)],
            Duration::from_millis(200),
        )
        .expect("send");
        assert_eq!(
            outcome,
            SessionControlOutcome::Unconfirmed(UnconfirmedReason::TimedOut)
        );
    }
}
