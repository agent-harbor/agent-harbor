// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M10: opening an `AttachSessionTerminal` stream on an
//! executor's enrollment connection.
//!
//! This lives in `ah-connectivity` rather than beside the access point because
//! two independent callers need it and neither can depend on the other: the
//! CLI's `ah session attach` (which reaches an executor through the server) and
//! the REST server's `WS /sessions/{id}/terminal` handler (which routes an
//! attach to whichever executor owns the session). The only things it needs
//! are `quinn` and the control-message vocabulary, both of which are here.

use anyhow::{Context, Result, bail};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

use crate::control_messages::{AttachErr, AttachOk, AttachSessionTerminal, ControlMessage};

/// How long to wait for the executor's `AttachOk`/`AttachErr`.
///
/// An executor that has accepted the stream but not answered is a different
/// failure from an unreachable one, and the caller surfaces it differently, so
/// this bound exists to make the distinction reachable at all rather than
/// leaving an attach hanging forever.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Cap on a control response, so a peer cannot make us buffer without limit.
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// An accepted attachment: the stream, the executor's answer, and any session
/// bytes that arrived alongside that answer.
///
/// `Debug` so a test that expected a REFUSAL can say what it got instead.
#[derive(Debug)]
pub struct AttachedStream {
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
    pub ok: AttachOk,
    /// Session bytes read in the same chunk as the handshake response.
    ///
    /// The executor writes `AttachOk` and then starts copying the session
    /// immediately, so the two routinely arrive together — there is no framing
    /// between them and nothing makes the executor pause. These bytes are the
    /// FRONT of the session stream and must be consumed before `recv`, or the
    /// attachment loses however much of the first backlog frame shared a chunk
    /// with the handshake. That loss is invisible: the terminal just paints a
    /// little less than it should, or desynchronizes outright if the missing
    /// bytes were a length prefix.
    pub leading: Vec<u8>,
}

/// Open an attach stream to an executor and complete the handshake.
///
/// The nested `Result` is deliberate. The outer one is a transport failure —
/// the connection is gone, the executor never answered — while the inner
/// `AttachErr` is the executor's considered refusal, which callers must render
/// differently: `session_not_found` is a 404 and `no_live_execution` is a 409,
/// and collapsing them into one error type would lose exactly the distinction
/// the user needs to know what to do next.
pub async fn open_attach_stream(
    connection: &quinn::Connection,
    request: AttachSessionTerminal,
) -> Result<std::result::Result<AttachedStream, AttachErr>> {
    let (mut send, mut recv) =
        connection.open_bi().await.context("open an attach stream to the executor")?;

    let epoch = request.connection_epoch;
    let message = ControlMessage::AttachSessionTerminal(request);
    let encoded = serde_json::to_vec(&message).context("serialize the attach request")?;
    send.write_all(&encoded).await.context("send the attach request")?;
    send.flush().await.context("flush the attach request")?;

    let expected_epoch = epoch;
    let (answer, leading) = read_control_response(&mut recv).await?;
    match answer {
        ControlMessage::AttachOk(ok) => {
            // Fence on the echoed epoch.
            //
            // The executor echoes the generation the caller named. If what
            // comes back is a DIFFERENT generation, this stream belongs to a
            // transport that has since been superseded — a reconnect raced
            // this attach — and its frames are another attachment's. Using it
            // would mix two sessions' output into one terminal, which is worse
            // than not attaching: the user would be typing into something
            // other than what they are reading.
            //
            // Only checked when the caller named an epoch. A caller that did
            // not is not tracking generations and has nothing to fence
            // against.
            if let Some(expected) = expected_epoch {
                if ok.connection_epoch != Some(expected) {
                    return Ok(Err(AttachErr {
                        code: "stale_connection_epoch".to_string(),
                        message: Some(format!(
                            "attach was answered for connection epoch {:?}, not {expected};                              the transport was superseded",
                            ok.connection_epoch
                        )),
                    }));
                }
            }
            Ok(Ok(AttachedStream {
                send,
                recv,
                ok,
                leading,
            }))
        }
        ControlMessage::AttachErr(err) => Ok(Err(err)),
        other => bail!(
            "the executor answered an attach with {:?}",
            std::mem::discriminant(&other)
        ),
    }
}

/// Read one JSON control message from a QUIC receive stream.
///
/// The executor writes the answer as a single JSON object with no framing, so
/// this accumulates until the buffer parses. Parsing is attempted after every
/// chunk because the answer is normally one datagram and waiting for the
/// stream to close would deadlock — the same stream carries the session
/// afterwards and is never closed.
async fn read_control_response(recv: &mut quinn::RecvStream) -> Result<(ControlMessage, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];

    let read_fut = async {
        loop {
            match recv.read(&mut chunk).await {
                Ok(Some(0)) => break,
                Ok(Some(n)) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(split) = split_leading_json(&buf) {
                        return Ok(split);
                    }
                    if buf.len() > MAX_RESPONSE_BYTES {
                        bail!("attach response too large");
                    }
                }
                Ok(None) => break,
                Err(err) => bail!("read error: {}", err),
            }
        }

        if buf.is_empty() {
            bail!("empty attach response");
        }

        split_leading_json(&buf).context("parse attach response")
    };

    tokio::time::timeout(RESPONSE_TIMEOUT, read_fut)
        .await
        .context("attach response timeout")?
}

/// Parse ONE JSON control message off the front of `buf`, returning it with
/// whatever followed it.
///
/// Parsing a prefix rather than the whole buffer is the point. The executor
/// answers and then immediately begins copying the session, with no framing
/// and no pause between them, so the handshake response and the first session
/// bytes routinely share one read. Demanding that the whole buffer be valid
/// JSON turns that ordinary case into `trailing characters at line 1` and
/// fails an attach that the executor accepted.
fn split_leading_json(buf: &[u8]) -> Option<(ControlMessage, Vec<u8>)> {
    let mut stream = serde_json::Deserializer::from_slice(buf).into_iter::<ControlMessage>();
    let message = stream.next()?.ok()?;
    Some((message, buf[stream.byte_offset()..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_bytes(epoch: Option<u64>) -> Vec<u8> {
        serde_json::to_vec(&ControlMessage::AttachOk(AttachOk {
            execution_id: "exec-1".into(),
            cols: 80,
            rows: 24,
            connection_epoch: epoch,
        }))
        .expect("encode")
    }

    #[test]
    fn the_answer_parses_when_it_arrives_alone() {
        let (message, leading) = split_leading_json(&ok_bytes(Some(3))).expect("parses");
        assert!(matches!(message, ControlMessage::AttachOk(_)));
        assert!(leading.is_empty(), "{leading:?}");
    }

    /// The case that broke a real attach: the executor answers and starts
    /// copying the session in the same breath, so both land in one read.
    #[test]
    fn session_bytes_sharing_the_answers_read_are_kept_not_rejected() {
        let mut buf = ok_bytes(Some(3));
        // A length-prefixed frame, exactly as the recorder would send it.
        buf.extend_from_slice(&5u32.to_le_bytes());
        buf.extend_from_slice(b"hello");

        let (message, leading) = split_leading_json(&buf)
            .expect("demanding the whole buffer be JSON fails an attach the executor accepted");
        assert!(matches!(message, ControlMessage::AttachOk(_)));
        assert_eq!(
            leading,
            [&5u32.to_le_bytes()[..], b"hello"].concat(),
            "the session's first bytes must survive the handshake"
        );
    }

    #[test]
    fn a_partial_answer_is_not_mistaken_for_a_whole_one() {
        let whole = ok_bytes(None);
        // Half an answer must not parse, or the caller would proceed on a
        // message it only partly received.
        assert!(split_leading_json(&whole[..whole.len() / 2]).is_none());
        assert!(split_leading_json(b"").is_none());
    }
}
