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

/// How long `ah session attach` keeps retrying a first connection that failed
/// transiently (see [`connect_within`]) when `--connect-timeout` is not given.
///
/// Long enough to ride out a server that is still starting, or a machine so
/// loaded that a loopback handshake misses its moment; short enough that an
/// attach to a server that is really down still ends with its error while the
/// user is looking.
pub const DEFAULT_FIRST_CONNECT_DEADLINE: Duration = Duration::from_secs(30);

/// First delay between first-connection attempts, doubling to
/// [`FIRST_CONNECT_MAX_DELAY`].
const FIRST_CONNECT_BASE_DELAY: Duration = Duration::from_millis(200);

/// Ceiling on the delay between first-connection attempts. Lower than the
/// reconnect ceiling: nothing is on the screen yet, so a server that has come
/// up should be found within a couple of seconds.
const FIRST_CONNECT_MAX_DELAY: Duration = Duration::from_secs(2);

/// The longest one connection attempt (TCP connect, TLS, WebSocket upgrade)
/// may take. `connect_async` itself has no bound, so a server that accepts the
/// connection and never answers the upgrade would otherwise hang the attach
/// with neither a terminal nor an error.
pub(crate) const CONNECT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// Parse `--connect-timeout`: `90s`, `2m`, `500ms`, or plain seconds; `0`
/// tries once.
pub fn parse_connect_timeout(value: &str) -> std::result::Result<Duration, String> {
    let value = value.trim();
    let invalid =
        || format!("invalid connect timeout {value:?}: expected e.g. 30s, 2m, 500ms, or seconds");
    let (number, unit_ms) = if let Some(number) = value.strip_suffix("ms") {
        (number, 1)
    } else if let Some(number) = value.strip_suffix('s') {
        (number, 1_000)
    } else if let Some(number) = value.strip_suffix('m') {
        (number, 60_000)
    } else {
        (value, 1_000)
    };
    let millis = number
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(unit_ms))
        .ok_or_else(invalid)?;
    Ok(Duration::from_millis(millis))
}

/// The retry budget of a first connection: capped exponential backoff that
/// never sleeps past a deadline.
///
/// Shared by the two first-contact steps of an attach — asking the server
/// whether it has the session, and opening the terminal WebSocket — so the
/// whole first connection, not each step, is bounded by `--connect-timeout`.
#[derive(Debug)]
pub struct FirstConnectBackoff {
    deadline: tokio::time::Instant,
    delay: Duration,
    budget: Duration,
}

impl FirstConnectBackoff {
    /// A budget of `budget` from now. `Duration::ZERO` allows no retry.
    pub fn new(budget: Duration) -> Self {
        Self {
            deadline: tokio::time::Instant::now() + budget,
            delay: FIRST_CONNECT_BASE_DELAY,
            budget,
        }
    }

    /// The whole budget this backoff was given.
    pub fn budget(&self) -> Duration {
        self.budget
    }

    /// Wait before the next attempt. `false` (without waiting) when the next
    /// attempt would start past the deadline: the caller gives up then.
    pub async fn pause(&mut self) -> bool {
        let now = tokio::time::Instant::now();
        if now + self.delay > self.deadline {
            return false;
        }
        tokio::time::sleep(self.delay).await;
        self.delay = (self.delay * 2).min(FIRST_CONNECT_MAX_DELAY);
        true
    }
}

/// Whether an I/O failure to reach the server may pass by itself: nothing is
/// listening yet, or the connection was dropped or timed out under load. A
/// name that does not resolve, a TLS failure and the like are not.
pub fn io_error_is_transient(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        err.kind(),
        ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
            | ErrorKind::BrokenPipe
            | ErrorKind::TimedOut
            | ErrorKind::UnexpectedEof
            | ErrorKind::AddrNotAvailable
    )
}

/// Whether a failed WebSocket upgrade is worth retrying: a transient I/O
/// failure ([`io_error_is_transient`]), a connection closed before the
/// handshake completed, or a `5xx` (a server or proxy that is starting, or
/// briefly unable to serve). A `4xx` — `401`, `403`, `404` — is the server's
/// answer and is not.
fn ws_error_is_transient(err: &tokio_tungstenite::tungstenite::Error) -> bool {
    use tokio_tungstenite::tungstenite::Error;
    use tokio_tungstenite::tungstenite::error::ProtocolError;
    match err {
        Error::Io(io) => io_error_is_transient(io),
        Error::Http(response) => response.status().is_server_error(),
        Error::ConnectionClosed
        | Error::AlreadyClosed
        | Error::Protocol(ProtocolError::HandshakeIncomplete) => true,
        _ => false,
    }
}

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

/// Connect to the server's terminal endpoint and present it as a byte stream,
/// trying once ([`connect_within`] with no retry budget).
pub async fn connect(request: AttachRequest) -> Result<DuplexStream> {
    connect_within(request, &mut FirstConnectBackoff::new(Duration::ZERO)).await
}

/// Connect to the server's terminal endpoint and present it as a byte stream.
///
/// Returns the follower's half of a duplex pair. The returned stream stays
/// usable across a transport drop: the pump behind it reconnects with capped
/// backoff and the server replays backlog on each attach, so the caller reads
/// one uninterrupted session-socket stream.
///
/// The first connection is retried only while its failure is transient
/// ([`ws_error_is_transient`]: nothing listening yet, a dropped or timed-out
/// connection, a `5xx`), with capped backoff until `backoff`'s deadline, after
/// which the last failure is reported. A server that ANSWERS the first attach
/// with a refusal is telling the user something — no such session, not
/// permitted — and retrying that would turn a clear refusal into a hang, so a
/// `4xx` fails at once. The one exception is a refused credential that can be
/// renewed (a stored session): it is renewed once and the upgrade retried.
pub async fn connect_within(
    request: AttachRequest,
    backoff: &mut FirstConnectBackoff,
) -> Result<DuplexStream> {
    let url = request.url()?;
    let client = request.client.clone();
    if let Some(client) = client.as_ref() {
        client.ensure_fresh_credential().await.map_err(|err| {
            anyhow::anyhow!("{}", crate::rest_cli::describe_rest_client_error(&err))
        })?;
    }
    let mut renewed = false;
    let mut attempts = 0u32;
    let socket = loop {
        attempts += 1;
        let err = match open_bounded(&url, client.as_ref()).await {
            Ok(socket) => break socket,
            Err(err) => err,
        };
        if is_unauthorized(&err) {
            let renewable = !renewed
                && match client.as_ref() {
                    Some(client) => client.renew_after_unauthorized().await.map_err(|err| {
                        anyhow::anyhow!("{}", crate::rest_cli::describe_rest_client_error(&err))
                    })?,
                    None => false,
                };
            if !renewable {
                bail!("{}", unauthorized_attach_message(&request));
            }
            renewed = true;
            continue;
        }
        if !ws_error_is_transient(&err) {
            return Err(err).with_context(|| format!("attach to {} at {url}", request.session_id));
        }
        tracing::debug!(
            url = %url,
            attempt = attempts,
            error = %err,
            "the first attach connection failed transiently; retrying"
        );
        if !backoff.pause().await {
            return Err(err).with_context(|| {
                if attempts == 1 {
                    format!("attach to {} at {url}", request.session_id)
                } else {
                    format!(
                        "attach to {} at {url}: still failing after {attempts} attempts in {}s \
                         (--connect-timeout)",
                        request.session_id,
                        backoff.budget().as_secs_f32()
                    )
                }
            });
        }
    };

    // Said once the attachment is live, with this process's id, so whoever
    // placed the attach (a multiplexer pane nobody may be watching) can tell
    // from the log that it connected rather than merely that it is running:
    // a first connection that keeps failing transiently is retried, alive,
    // until its deadline.
    tracing::info!(
        pid = std::process::id(),
        session_id = %request.session_id,
        attempts,
        "terminal attach connected"
    );
    let (follower_side, pump_side) = tokio::io::duplex(DUPLEX_BUFFER);
    tokio::spawn(pump(socket, pump_side, url, client));
    Ok(follower_side)
}

/// How long the daemon keeps retrying the first connection of an attach it
/// brokers (see [`daemon_terminal_opener`]). Shorter than the CLI's default:
/// the server is already known to be online (the routing table hands out its
/// pooled client only then), and the CLI waits for this answer.
const DAEMON_FIRST_CONNECT_DEADLINE: Duration = Duration::from_secs(10);

/// Self-Hosted-Fleet M13: the resident daemon's
/// [`ah_server::upstream::TerminalOpener`].
///
/// `ah session attach <ID>` of a session on a connected server, with no
/// `--server`, asks the daemon (`AttachSessionTerminal` on the control
/// socket); the daemon resolves the session through its routing table and
/// calls this with the server's pooled client. The attach is then exactly the
/// one `ah session attach --server <name>` makes — this module's terminal
/// WebSocket, its framing, its reconnect, the client's credential on the
/// upgrade and its renewal on a `401` — only it runs in the daemon, which
/// holds the credential, and the CLI reads the resulting session-socket
/// stream over its control connection.
///
/// The WebSocket is a connection of its own from the daemon to the server
/// for as long as the attach lasts: a WebSocket upgrade is an HTTP/1.1
/// exchange (RFC 6455 §4.1) and cannot ride the pool's HTTP/2 connection
/// without RFC 8441, which neither side's HTTP stack serves. The CLI itself
/// still opens no connection to the server.
pub fn daemon_terminal_opener() -> ah_server::upstream::TerminalOpener {
    std::sync::Arc::new(|session_id, client, options| {
        Box::pin(async move {
            let request = AttachRequest {
                server: client.base_url().as_str().trim_end_matches('/').to_string(),
                session_id,
                read_only: options.read_only,
                backlog: options.backlog,
                cols: options.cols.max(1),
                rows: options.rows.max(1),
                client: Some(client),
            };
            let mut backoff = FirstConnectBackoff::new(DAEMON_FIRST_CONNECT_DEADLINE);
            connect_within(request, &mut backoff)
                .await
                .map(|stream| Box::new(stream) as ah_ipc::BoxedIpcStream)
                .map_err(|error| format!("{error:#}"))
        })
    })
}

/// [`open`], bounded by [`CONNECT_ATTEMPT_TIMEOUT`]; running out of time is
/// reported as a `TimedOut` I/O error, which is transient.
async fn open_bounded(
    url: &str,
    client: Option<&ah_rest_client::RestClient>,
) -> std::result::Result<Socket, tokio_tungstenite::tungstenite::Error> {
    match tokio::time::timeout(CONNECT_ATTEMPT_TIMEOUT, open(url, client)).await {
        Ok(result) => result,
        Err(_) => Err(tokio_tungstenite::tungstenite::Error::Io(
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "no answer to the WebSocket upgrade within {}s",
                    CONNECT_ATTEMPT_TIMEOUT.as_secs()
                ),
            ),
        )),
    }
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
            // A follower that left while the transport was down (the user
            // detached, or the control connection a daemon-brokered attach
            // rides closed) ends the attachment here: nothing reads it any
            // more, and in the resident daemon (Self-Hosted-Fleet M13) a
            // reconnect loop nobody reads would outlive the attach for as
            // long as the server stays unreachable or refuses the session.
            if outbound_rx.is_closed() {
                break 'attached;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_RECONNECT_DELAY);
            if outbound_rx.is_closed() {
                break 'attached;
            }
            match open_bounded(&url, client.as_ref()).await {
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn a_frame_is_handed_over_body_and_all() {
        // The prefix is read; the body is not touched. A body containing what
        // looks like another length prefix must not be re-split.
        let hostile = framed(&[0x04, 0x00, 0x00, 0x00, 0xff, 0xfe, 0x00, 0x80]);
        let mut pending = hostile.clone();
        assert_eq!(take_frame(&mut pending).expect("frame"), hostile);
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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

    // -- The first connection: transient failures are retried, refusals not --

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::{TcpListener, TcpStream};

    /// A budget no test here should come near: a retried attach finishes
    /// long before it, and a refusal must not wait for it at all.
    const GENEROUS: Duration = Duration::from_secs(60);

    /// "At once", with room for a heavily loaded machine — still far below
    /// [`GENEROUS`], which a refusal that was retried would wait out.
    const AT_ONCE: Duration = Duration::from_secs(10);

    /// How a fake server answers one connection.
    #[derive(Clone, Copy, Debug)]
    enum Reply {
        /// A plain HTTP response with this status (no upgrade).
        Status(u16),
        /// Accept the WebSocket upgrade and hold the connection open.
        Upgrade,
        /// Accept the WebSocket upgrade, then close it at once (the
        /// transport dropping under a live attachment).
        UpgradeThenClose,
    }

    /// A loopback port with nothing listening on it (yet).
    /// Ports this process has already handed out, so two tests running at the
    /// same time cannot be given the same one.
    ///
    /// CAREFUL: `bind(0)` promises only that the port is free *now*. The
    /// listener below is dropped before the caller's mock server binds it, so
    /// two concurrent callers can be handed the identical number -- and these
    /// tests run concurrently (`serial_test::parallel`). That is not a
    /// hypothetical: in run 44300242055, job 134807678854, the
    /// "connects after the 503s" test failed with `HTTP error: 403
    /// Forbidden`, a status only the *refusal* test's mock serves, and the
    /// refusal test in the same shard saw its server answer twice. One port,
    /// two tests, two failures that look like unrelated flakes.
    ///
    /// A process-local record of what has been handed out closes it, and
    /// keeps every test's semantics -- including the ones that need a
    /// connection *refused* until their server starts, which reserving the
    /// port by holding the listener open would have quietly broken.
    static HANDED_OUT: std::sync::Mutex<std::collections::BTreeSet<u16>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());

    async fn unused_port() -> u16 {
        for _ in 0..64 {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = listener.local_addr().expect("local addr").port();
            drop(listener);
            if HANDED_OUT.lock().expect("the port record").insert(port) {
                return port;
            }
        }
        panic!("no unused port after 64 tries");
    }

    /// Read one HTTP request head off `stream`.
    async fn read_request_head(stream: &mut TcpStream) {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match stream.read(&mut byte).await {
                Ok(1) => head.push(byte[0]),
                _ => return,
            }
        }
    }

    /// Serve `replies` on `port` (the last one repeats), counting the
    /// connections answered; starts listening only after `after`.
    fn serve_later(port: u16, after: Duration, replies: Vec<Reply>) -> Arc<AtomicUsize> {
        let answered = Arc::new(AtomicUsize::new(0));
        let counter = answered.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("rebind the port");
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let reply = replies[n.min(replies.len() - 1)];
                tokio::spawn(async move {
                    match reply {
                        Reply::Upgrade => {
                            if let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await {
                                while let Some(Ok(_)) = socket.next().await {}
                            }
                        }
                        Reply::UpgradeThenClose => {
                            if let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await {
                                let _ = socket.close(None).await;
                            }
                        }
                        Reply::Status(status) => {
                            read_request_head(&mut stream).await;
                            let response = format!(
                                "HTTP/1.1 {status} Status\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(response.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        }
                    }
                });
            }
        });
        answered
    }

    fn request_to(port: u16) -> AttachRequest {
        AttachRequest {
            server: format!("http://127.0.0.1:{port}"),
            session_id: "sess-first-connect".into(),
            read_only: false,
            backlog: None,
            cols: 80,
            rows: 24,
            client: None,
        }
    }

    /// Regression (Self-Hosted-Fleet M6): an attach placed in a multiplexer
    /// pane exited at once when its first connection failed, leaving a pane
    /// with nothing in it. Started before the server listens, it now
    /// connects once the server is up.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_attach_started_before_the_server_listens_connects_once_it_does() {
        let port = unused_port().await;
        let answered = serve_later(port, Duration::from_millis(1500), vec![Reply::Upgrade]);
        let mut backoff = FirstConnectBackoff::new(GENEROUS);
        let stream = connect_within(request_to(port), &mut backoff).await;
        assert!(
            stream.is_ok(),
            "the attach must connect once the server listens: {stream:?}"
        );
        assert_eq!(answered.load(Ordering::SeqCst), 1);
    }

    /// Regression (Self-Hosted-Fleet M13 review): a follower that leaves
    /// while the transport is down ends the pump. The resident daemon runs
    /// this pump for every attach it brokers; before the fix, a detach during
    /// a reconnect left it retrying, unread, for as long as the server kept
    /// refusing (here `404`, as for a session that ended), backing off to
    /// [`MAX_RECONNECT_DELAY`] and never noticing the follower was gone.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_follower_that_leaves_during_a_reconnect_ends_the_pump() {
        let port = unused_port().await;
        let answered = serve_later(
            port,
            Duration::ZERO,
            vec![Reply::UpgradeThenClose, Reply::Status(404)],
        );
        let url = format!("ws://127.0.0.1:{port}/attach");
        // The listener binds in a spawned task: wait for the first upgrade.
        let deadline = tokio::time::Instant::now() + AT_ONCE;
        let socket = loop {
            match tokio_tungstenite::connect_async(url.as_str()).await {
                Ok((socket, _)) => break socket,
                Err(error) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "the fake server never accepted: {error}"
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        };
        let (follower, pump_side) = tokio::io::duplex(DUPLEX_BUFFER);
        let pump = tokio::spawn(pump(socket, pump_side, url, None));

        // The server closed the attachment; wait until the pump is retrying
        // (a refused reconnect has been answered).
        let deadline = tokio::time::Instant::now() + AT_ONCE;
        while answered.load(Ordering::SeqCst) < 2 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the pump never tried to reconnect"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // The follower leaves: the pump must end within a reconnect delay or
        // two, not keep retrying (its delays grow towards 30 s).
        drop(follower);
        let ended = tokio::time::timeout(AT_ONCE, pump).await;
        assert!(
            ended.is_ok(),
            "the pump kept reconnecting after its follower left ({} connections)",
            answered.load(Ordering::SeqCst)
        );
    }

    /// A server that is starting (`503`) is asked again until it accepts.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_attach_answered_503_while_the_server_starts_connects_when_it_is_ready() {
        let port = unused_port().await;
        let answered = serve_later(
            port,
            Duration::ZERO,
            vec![Reply::Status(503), Reply::Status(503), Reply::Upgrade],
        );
        let mut backoff = FirstConnectBackoff::new(GENEROUS);
        let stream = connect_within(request_to(port), &mut backoff).await;
        assert!(
            stream.is_ok(),
            "the attach must connect after the 503s: {stream:?}"
        );
        assert_eq!(answered.load(Ordering::SeqCst), 3);
    }

    /// A refusal is the server's answer: `404` (no such session), `403` and
    /// `401` fail at the first answer, however long the budget, and a `401`
    /// still says how to authenticate.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_refused_attach_fails_at_once() {
        for status in [404u16, 403, 401] {
            let port = unused_port().await;
            let answered = serve_later(port, Duration::ZERO, vec![Reply::Status(status)]);
            let started = std::time::Instant::now();
            let mut backoff = FirstConnectBackoff::new(GENEROUS);
            let err = connect_within(request_to(port), &mut backoff)
                .await
                .expect_err("a refusal must fail");
            assert!(
                started.elapsed() < AT_ONCE,
                "a {status} must not be retried: took {:?}",
                started.elapsed()
            );
            assert_eq!(answered.load(Ordering::SeqCst), 1, "{status}: asked once");
            let message = format!("{err:#}");
            if status == 401 {
                assert!(message.contains("ah login"), "{message}");
            } else {
                assert!(message.contains(&status.to_string()), "{message}");
            }
        }
    }

    /// A server that never comes up ends the attach once the budget is
    /// spent, naming the last failure and the flag that sets the budget.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_attach_to_a_server_that_never_listens_gives_up_at_its_deadline() {
        let port = unused_port().await;
        let started = std::time::Instant::now();
        let mut backoff = FirstConnectBackoff::new(Duration::from_secs(1));
        let err = connect_within(request_to(port), &mut backoff)
            .await
            .expect_err("nothing ever listens");
        let message = format!("{err:#}");
        assert!(message.contains("--connect-timeout"), "{message}");
        assert!(
            started.elapsed() < AT_ONCE,
            "the deadline bounds the wait: {:?}",
            started.elapsed()
        );
    }

    /// The lookup before the upgrade retries the same way: a server that is
    /// down, then starting (`503`), is asked until it answers; its `404`
    /// ("no such session") is final, and a `401` fails naming `ah login`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_session_lookup_retries_transient_failures_and_not_refusals() {
        let lookup = |port: u16| async move {
            let target = crate::rest_cli::RestTarget::from_base_url(
                &format!("http://127.0.0.1:{port}"),
                ah_rest_client::AuthConfig::default(),
            )
            .expect("target");
            let mut backoff = FirstConnectBackoff::new(GENEROUS);
            crate::session_cmd::session_exists_in_fleet(
                &target,
                "sess-first-connect",
                &format!("http://127.0.0.1:{port}"),
                &mut backoff,
            )
            .await
        };

        let port = unused_port().await;
        let answered = serve_later(
            port,
            Duration::from_millis(1000),
            vec![Reply::Status(503), Reply::Status(404)],
        );
        assert!(!lookup(port).await.expect("a 404 is an answer"));
        assert_eq!(
            answered.load(Ordering::SeqCst),
            2,
            "the 503 was asked again"
        );

        let port = unused_port().await;
        let answered = serve_later(port, Duration::ZERO, vec![Reply::Status(404)]);
        let started = std::time::Instant::now();
        assert!(!lookup(port).await.expect("a 404 is an answer"));
        assert!(started.elapsed() < AT_ONCE, "{:?}", started.elapsed());
        assert_eq!(answered.load(Ordering::SeqCst), 1, "a 404 is asked once");

        let port = unused_port().await;
        let answered = serve_later(port, Duration::ZERO, vec![Reply::Status(401)]);
        let started = std::time::Instant::now();
        let err = lookup(port).await.expect_err("a 401 must fail");
        assert!(format!("{err:#}").contains("ah login"), "{err:#}");
        assert!(started.elapsed() < AT_ONCE, "{:?}", started.elapsed());
        assert_eq!(answered.load(Ordering::SeqCst), 1, "a 401 is asked once");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn connect_timeouts_parse_with_units() {
        assert_eq!(parse_connect_timeout("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(parse_connect_timeout("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(
            parse_connect_timeout("500ms"),
            Ok(Duration::from_millis(500))
        );
        assert_eq!(parse_connect_timeout("45"), Ok(Duration::from_secs(45)));
        assert_eq!(parse_connect_timeout("0"), Ok(Duration::ZERO));
        assert!(parse_connect_timeout("soon").is_err());
        assert!(parse_connect_timeout("-1s").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn transient_failures_are_told_from_answers() {
        use std::io::{Error, ErrorKind};
        use tokio_tungstenite::tungstenite::Error as WsError;
        use tokio_tungstenite::tungstenite::http::Response;
        for kind in [
            ErrorKind::ConnectionRefused,
            ErrorKind::TimedOut,
            ErrorKind::ConnectionReset,
        ] {
            assert!(
                ws_error_is_transient(&WsError::Io(Error::from(kind))),
                "{kind:?}"
            );
        }
        assert!(!ws_error_is_transient(&WsError::Io(Error::other(
            "no such host"
        ))));
        let http = |status: u16| {
            WsError::Http(Response::builder().status(status).body(None).expect("response"))
        };
        for status in [500u16, 502, 503, 504] {
            assert!(ws_error_is_transient(&http(status)), "{status}");
        }
        for status in [400u16, 401, 403, 404] {
            assert!(!ws_error_is_transient(&http(status)), "{status}");
        }
    }

    /// The backoff never sleeps past its deadline, and a zero budget allows
    /// no retry at all.
    #[tokio::test(start_paused = true)]
    #[serial_test::parallel(env)]
    async fn the_first_connect_backoff_stops_at_its_deadline() {
        assert!(!FirstConnectBackoff::new(Duration::ZERO).pause().await);
        let started = tokio::time::Instant::now();
        let mut backoff = FirstConnectBackoff::new(Duration::from_secs(10));
        let mut pauses = 0;
        while backoff.pause().await {
            pauses += 1;
        }
        let waited = started.elapsed();
        assert!(waited <= Duration::from_secs(10), "{waited:?}");
        assert!(
            waited >= Duration::from_secs(8),
            "the budget is used: {waited:?}"
        );
        assert!(pauses > 3, "capped exponential steps: {pauses}");
    }
}
