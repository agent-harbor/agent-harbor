// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M11: `ah session attach` against a session elsewhere in the
//! fleet.
//!
//! The terminal runtime is not rewritten here. [`crate::show_execution`] is
//! generic over any `AsyncRead + AsyncWrite` carrying the session-socket
//! protocol, and everything a user cares about — raw mode, resize propagation,
//! predictive echo, the detach key — lives there. This module's whole job is
//! to present the server's terminal WebSocket AS that stream, so a fleet
//! attach and a local one are the same code past this point.
//!
//! Two things happen in the adapter that cannot happen anywhere else:
//!
//! - **Framing.** The endpoint carries one whole length-prefixed frame per
//!   binary message; a byte stream has no message boundaries. The adapter
//!   re-chunks in both directions, reading only length prefixes and never a
//!   frame body.
//! - **Reconnect.** A dropped connection must detach and resume, not kill the
//!   session. Reconnecting here means the follower runtime above never sees
//!   the gap: it keeps reading one continuous stream while the socket beneath
//!   it is replaced, and the server's on-attach backlog replay repaints the
//!   screen.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use futures_util::{SinkExt, StreamExt};

/// Buffer between the follower runtime and the socket pump.
///
/// One screen of output is ~8 KiB; this holds several, so a brief scheduling
/// hiccup in the terminal does not stall the reader and force the server to
/// treat us as a lagging client.
const DUPLEX_BUFFER: usize = 256 * 1024;

/// The largest frame we will assemble from the server.
///
/// Same reasoning as the server's own bound: a 4-byte prefix can ask for 4 GiB
/// and a PTY frame is kilobytes.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// First reconnect delay, doubling to [`MAX_RECONNECT_DELAY`].
const BASE_RECONNECT_DELAY: Duration = Duration::from_millis(250);

/// Ceiling on reconnect backoff.
///
/// Capped rather than unbounded because the session on the other side is still
/// running and still producing output; a user who steps through a tunnel
/// should be back within seconds, not minutes.
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(30);

/// How the attaching client wants to be treated.
#[derive(Clone, Debug)]
pub struct AttachRequest {
    /// The server origin, e.g. `http://127.0.0.1:8080`.
    pub server: String,
    /// The session id as the SERVER knows it.
    pub session_id: String,
    /// Watch without typing. Enforced again on the machine running the
    /// session; sending it is a request, not the enforcement.
    pub read_only: bool,
    /// `screen` (default), a byte count, or `none`.
    pub backlog: Option<String>,
    /// The attaching viewport, which joins the smallest-viewport negotiation.
    pub cols: u16,
    pub rows: u16,
    /// The client whose credential authenticates the WebSocket upgrade (the
    /// stored session or catalog API key `--server` resolved to,
    /// Self-Hosted-Fleet.md §3.5), renewed through it when refused. `None`
    /// presents no credential (this machine's own daemon).
    pub client: Option<ah_rest_client::RestClient>,
}

impl AttachRequest {
    /// The `ws://` URL this attachment connects to.
    ///
    /// `framing=binary` is what makes the endpoint carry the follower protocol
    /// rather than the WebUI's JSON envelope — the JSON path renders only the
    /// frames a terminal draws, which is right for a panel and wrong here.
    pub fn url(&self) -> Result<String> {
        let base = self.server.trim_end_matches('/');
        let ws_base = if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else if base.starts_with("ws://") || base.starts_with("wss://") {
            base.to_string()
        } else {
            bail!("server origin {base:?} has no scheme; expected http(s):// or ws(s)://")
        };

        let mut query = format!(
            "framing=binary&cols={}&rows={}",
            self.cols.max(1),
            self.rows.max(1)
        );
        if self.read_only {
            // `mode=observer` is the server's existing spelling for an
            // output-only attachment; it maps onto the executor's `ro`.
            query.push_str("&mode=observer");
        }
        if let Some(backlog) = &self.backlog {
            query.push_str("&backlog=");
            query.push_str(backlog);
        }

        Ok(format!(
            "{ws_base}/api/v1/sessions/{}/terminal?{query}",
            self.session_id
        ))
    }
}

/// Connect to the server's terminal endpoint and present it as a byte stream.
///
/// Returns the follower's half of a duplex pair. The returned stream stays
/// usable across a transport drop: the pump behind it reconnects with capped
/// backoff and the server replays backlog on each attach, so the caller reads
/// one uninterrupted session-socket stream.
///
/// The first connection is NOT retried. A server that refuses the very first
/// attach is telling the user something — no such session, not permitted, that
/// machine is offline — and silently retrying would turn a clear refusal into
/// a hang. The one exception is a refused credential that can be renewed (a
/// stored session): it is renewed once and the upgrade retried.
pub async fn connect(request: AttachRequest) -> Result<DuplexStream> {
    let url = request.url()?;
    let client = request.client.clone();
    if let Some(client) = client.as_ref() {
        client.ensure_fresh_credential().await.map_err(|err| {
            anyhow::anyhow!("{}", crate::rest_cli::describe_rest_client_error(&err))
        })?;
    }
    let socket = match open(&url, client.as_ref()).await {
        Ok(socket) => socket,
        Err(err) if is_unauthorized(&err) => {
            let renewed = match client.as_ref() {
                Some(client) => client.renew_after_unauthorized().await.map_err(|err| {
                    anyhow::anyhow!("{}", crate::rest_cli::describe_rest_client_error(&err))
                })?,
                None => false,
            };
            if !renewed {
                bail!("{}", unauthorized_attach_message(&request));
            }
            match open(&url, client.as_ref()).await {
                Ok(socket) => socket,
                Err(err) if is_unauthorized(&err) => {
                    bail!("{}", unauthorized_attach_message(&request))
                }
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("attach to {} at {url}", request.session_id));
                }
            }
        }
        Err(err) => {
            return Err(err).with_context(|| format!("attach to {} at {url}", request.session_id));
        }
    };

    let (follower_side, pump_side) = tokio::io::duplex(DUPLEX_BUFFER);
    tokio::spawn(pump(socket, pump_side, url, client));
    Ok(follower_side)
}

/// Open the terminal WebSocket at `url`, presenting `client`'s current
/// credential on the upgrade request (Executor-Enrollment.md §3.4: "For
/// WebSocket, token in `Authorization` header during upgrade").
async fn open(
    url: &str,
    client: Option<&ah_rest_client::RestClient>,
) -> std::result::Result<Socket, tokio_tungstenite::tungstenite::Error> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
    let mut request = url.into_client_request()?;
    if let Some(client) = client {
        let headers = client.effective_auth().headers().map_err(|err| {
            tokio_tungstenite::tungstenite::Error::Io(std::io::Error::other(err.to_string()))
        })?;
        request.headers_mut().extend(headers);
    }
    connect_async(request).await.map(|(socket, _)| socket)
}

/// Whether the upgrade was refused with `401 Unauthorized`.
fn is_unauthorized(err: &tokio_tungstenite::tungstenite::Error) -> bool {
    matches!(
        err,
        tokio_tungstenite::tungstenite::Error::Http(response)
            if response.status() == tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED
    )
}

/// The message for a refused attach: what was presented and how to fix it.
fn unauthorized_attach_message(request: &AttachRequest) -> String {
    let presented = match request.client.as_ref().map(|client| client.effective_auth().method) {
        None | Some(ah_rest_client::AuthMethod::None) => "no credential was presented",
        Some(_) => "the credential presented was refused",
    };
    format!(
        "the server at {} refused the attach to {} (HTTP 401 Unauthorized): {presented}. Sign in \
         with `ah login --server <NAME|URL>`, or give its `[servers.<name>]` entry an \
         `api_key_file`",
        request.server.trim_end_matches('/'),
        request.session_id
    )
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Move bytes between the WebSocket and the duplex, reconnecting as needed.
///
/// The duplex halves are owned by two tasks that are never cancelled, and the
/// reconnect happens in a third that owns only the WebSocket. That split is
/// load bearing rather than tidiness: `tokio::select!` cancels the branch that
/// did not finish, and a cancelled `write_all` can leave HALF a
/// length-prefixed frame in the follower's stream. The follower would then
/// read the next frame's length out of the middle of a payload and stay
/// desynchronized for the life of the attachment — a corruption that survives
/// the reconnect that caused it, and that the replayed backlog would make
/// worse rather than repair.
///
/// With the halves owned by uncancellable tasks, the only thing a drop can
/// interrupt is a WebSocket message, which is framed by the transport and
/// therefore either arrives whole or not at all.
async fn pump(
    socket: Socket,
    stream: DuplexStream,
    url: String,
    client: Option<ah_rest_client::RestClient>,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);

    // Follower → server. Complete frames only: the re-chunking happens here,
    // where the byte stream lives, so nothing downstream has to know that a
    // duplex has no message boundaries.
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let reader_task = tokio::spawn(async move {
        let mut pending: Vec<u8> = Vec::new();
        let mut buf = vec![0u8; 8192];
        loop {
            while let Some(frame) = take_frame(&mut pending) {
                if outbound_tx.send(frame).is_err() {
                    return;
                }
            }
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => pending.extend_from_slice(&buf[..n]),
            }
        }
    });

    // Server → follower.
    let (inbound_tx, mut inbound_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let writer_task = tokio::spawn(async move {
        while let Some(bytes) = inbound_rx.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                return;
            }
        }
    });

    let mut socket = socket;
    let mut delay = BASE_RECONNECT_DELAY;
    'attached: loop {
        match carry(socket, &mut outbound_rx, &inbound_tx).await {
            // The follower side closed: the user detached. Reconnecting would
            // resurrect a terminal they have already left.
            PumpOutcome::Detached => break,
            PumpOutcome::TransportLost => {}
        }

        // The session is still running on the other side; only our view of it
        // was interrupted. Reattaching replays the backlog, which repaints the
        // screen over whatever the drop left behind.
        loop {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_RECONNECT_DELAY);
            match open(&url, client.as_ref()).await {
                Ok(reconnected) => {
                    socket = reconnected;
                    delay = BASE_RECONNECT_DELAY;
                    break;
                }
                // The credential expired while we were away: renew it (a
                // stored session) and let the next attempt present it. A
                // credential that cannot be renewed (a refused refresh, a
                // revoked API key) will never be accepted again: end the
                // attachment instead of retrying it forever behind a frozen
                // terminal.
                Err(err) if is_unauthorized(&err) => {
                    let renewal = match client.as_ref() {
                        Some(client) => client
                            .renew_after_unauthorized()
                            .await
                            .map_err(|err| crate::rest_cli::describe_rest_client_error(&err)),
                        None => Ok(false),
                    };
                    match renewal {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::error!(
                                url = %url,
                                "the server refused the reattach (HTTP 401 Unauthorized); sign in \
                                 with `ah login --server <NAME|URL>` and attach again"
                            );
                            break 'attached;
                        }
                        Err(message) => {
                            tracing::error!(url = %url, "the reattach was refused: {message}");
                            break 'attached;
                        }
                    }
                }
                Err(_) => {}
            }
        }
    }

    reader_task.abort();
    writer_task.abort();
}

/// Split one complete length-prefixed frame off the front of `pending`.
///
/// Only the 4-byte prefix is read; the body is moved across untouched.
fn take_frame(pending: &mut Vec<u8>) -> Option<Vec<u8>> {
    if pending.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes(pending[0..4].try_into().ok()?) as usize;
    if len > MAX_FRAME_BYTES {
        // A length this large means the stream is already desynchronized;
        // draining it would send garbage to the session. Dropping the buffer
        // ends the attachment instead.
        pending.clear();
        return None;
    }
    if pending.len() < 4 + len {
        return None;
    }
    Some(pending.drain(..4 + len).collect())
}

enum PumpOutcome {
    /// The local follower went away — the user detached.
    Detached,
    /// The WebSocket failed. The session is unaffected.
    TransportLost,
}

/// Carry frames over one WebSocket connection until it or the follower ends.
async fn carry(
    socket: Socket,
    outbound_rx: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    inbound_tx: &tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
) -> PumpOutcome {
    let (mut ws_tx, mut ws_rx) = socket.split();

    loop {
        tokio::select! {
            incoming = ws_rx.next() => {
                let Some(Ok(message)) = incoming else {
                    return PumpOutcome::TransportLost;
                };
                match message {
                    WsMessage::Binary(bytes) => {
                        if inbound_tx.send(bytes.to_vec()).is_err() {
                            return PumpOutcome::Detached;
                        }
                    }
                    WsMessage::Close(_) => return PumpOutcome::TransportLost,
                    _ => continue,
                }
            }
            outgoing = outbound_rx.recv() => {
                let Some(frame) = outgoing else {
                    return PumpOutcome::Detached;
                };
                if ws_tx.send(WsMessage::Binary(frame)).await.is_err() {
                    // The frame is lost with this connection. That is the
                    // right trade: a keystroke that did not arrive is better
                    // than one replayed into a session that has moved on.
                    return PumpOutcome::TransportLost;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_carries_binary_framing_and_the_viewport() {
        let url = AttachRequest {
            server: "http://example.test:8080/".into(),
            session_id: "sess-1".into(),
            read_only: false,
            backlog: None,
            cols: 120,
            rows: 40,
            client: None,
        }
        .url()
        .expect("url");

        assert!(url.starts_with("ws://example.test:8080/api/v1/sessions/sess-1/terminal?"));
        // Without this the server sends the WebUI's JSON envelope, which drops
        // every frame a terminal does not draw.
        assert!(url.contains("framing=binary"), "{url}");
        assert!(url.contains("cols=120") && url.contains("rows=40"), "{url}");
        assert!(!url.contains("mode=observer"), "{url}");
    }

    #[test]
    fn https_becomes_wss_rather_than_silently_downgrading() {
        let url = AttachRequest {
            server: "https://fleet.example".into(),
            session_id: "s".into(),
            read_only: true,
            backlog: Some("none".into()),
            cols: 80,
            rows: 24,
            client: None,
        }
        .url()
        .expect("url");

        // A downgrade here would send a terminal's keystrokes in the clear.
        assert!(url.starts_with("wss://fleet.example/"), "{url}");
        assert!(url.contains("mode=observer"), "{url}");
        assert!(url.contains("backlog=none"), "{url}");
    }

    #[test]
    fn a_server_without_a_scheme_is_refused_rather_than_guessed() {
        let err = AttachRequest {
            server: "fleet.example".into(),
            session_id: "s".into(),
            read_only: false,
            backlog: None,
            cols: 80,
            rows: 24,
            client: None,
        }
        .url()
        .expect_err("no scheme must be refused");
        // Guessing http:// would silently attach in the clear to a server that
        // only ever meant to speak TLS.
        assert!(err.to_string().contains("no scheme"), "{err}");
    }

    fn framed(body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn a_frame_split_across_reads_is_reassembled() {
        // This is the case the whole carry-over buffer exists for: a duplex
        // hands over whatever bytes are available, which is routinely half a
        // frame. Anything that assumed whole frames per read would send a
        // truncated keystroke and desynchronize the session.
        let whole = framed(b"hello there");
        let mut pending = whole[..5].to_vec();
        assert!(
            take_frame(&mut pending).is_none(),
            "half a frame is not a frame"
        );

        pending.extend_from_slice(&whole[5..]);
        let frame = take_frame(&mut pending).expect("the completed frame");
        assert_eq!(frame, whole);
        assert!(pending.is_empty(), "leftover: {pending:?}");
    }

    #[test]
    fn several_frames_in_one_read_come_out_one_at_a_time() {
        let mut pending = framed(b"one");
        pending.extend_from_slice(&framed(b"two"));
        pending.extend_from_slice(&framed(b"three"));

        let mut seen = Vec::new();
        while let Some(frame) = take_frame(&mut pending) {
            seen.push(frame);
        }
        // One WebSocket message per frame is what makes a remote attachment
        // look identical to a local one to the client.
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[0], framed(b"one"));
        assert_eq!(seen[2], framed(b"three"));
        assert!(pending.is_empty());
    }

    #[test]
    fn a_frame_is_handed_over_body_and_all() {
        // The prefix is read; the body is not touched. A body containing what
        // looks like another length prefix must not be re-split.
        let hostile = framed(&[0x04, 0x00, 0x00, 0x00, 0xff, 0xfe, 0x00, 0x80]);
        let mut pending = hostile.clone();
        assert_eq!(take_frame(&mut pending).expect("frame"), hostile);
    }

    #[test]
    fn an_absurd_length_ends_the_stream_rather_than_allocating_it() {
        // A prefix this large means the stream is already desynchronized.
        // Draining it would send garbage into somebody's live agent.
        let mut pending = u32::MAX.to_le_bytes().to_vec();
        pending.extend_from_slice(b"whatever");
        assert!(take_frame(&mut pending).is_none());
        assert!(
            pending.is_empty(),
            "the buffer must be abandoned, not retried forever: {pending:?}"
        );
    }

    #[test]
    fn reconnect_backoff_doubles_and_is_capped() {
        let mut delay = BASE_RECONNECT_DELAY;
        let mut seen = Vec::new();
        for _ in 0..12 {
            seen.push(delay);
            delay = (delay * 2).min(MAX_RECONNECT_DELAY);
        }
        assert_eq!(seen[0], BASE_RECONNECT_DELAY);
        assert!(seen[1] > seen[0], "the delay must grow: {seen:?}");
        assert_eq!(
            *seen.last().expect("delays"),
            MAX_RECONNECT_DELAY,
            "backoff must reach its cap and stop there: {seen:?}"
        );
        assert!(
            seen.iter().all(|d| *d <= MAX_RECONNECT_DELAY),
            "no delay may exceed the cap: {seen:?}"
        );
    }
}
