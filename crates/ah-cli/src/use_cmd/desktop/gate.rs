// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The login-session gate (SEC-828, `specs/Computer-Use/Login-Session-Gate.md`
//! § "Gate request rules").
//!
//! A macOS `local` desktop session's Appium drives the operator's own login
//! session. The gate is the session's only client-facing endpoint: an HTTP
//! reverse proxy on `127.0.0.1`, run inside the session's lifecycle host,
//! that forwards to Appium only a request carrying the session's client
//! token ([`GateSecret`], `X-AH-Desktop-Token`) for a path under the
//! session's gate base path, sent by a local, non-browser client.
//!
//! Each connection is handled in this order:
//!
//! 1. **Framing.** The header block is read by the gate itself, within
//!    [`HEADER_TIMEOUT`] and at most [`MAX_HEADER_BYTES`]; a block that is
//!    late, too long, malformed or has ambiguous body framing closes the
//!    connection without an answer.
//! 2. **Host**, 3. **browser request headers**, 4. **method and upgrade**,
//!    5. **client token** (compared in constant time), 6. **path**, and the
//!    declared length and encoding of 7. **the body** are checked on that
//!    header block alone. A refused request is answered by the gate with a
//!    short plain-text body and `Connection: close`; nothing is forwarded,
//!    and the body is never parsed: the gate discards at most [`DRAIN_BYTES`]
//!    of it for at most [`DRAIN_TIME`], so the client can read the answer,
//!    and closes.
//! 7. A body is read only for an admitted request, up to [`MAX_BODY_BYTES`].
//! 8. A new-session request whose capabilities would point the driver at
//!    another server or port, or make it run or launch anything other than
//!    an application by bundle id ([`REFUSED_CAPABILITIES`], an
//!    `automationName` other than `Mac2`, `serverStartupTimeout` above
//!    [`MAX_SERVER_STARTUP_TIMEOUT_MS`]), at any depth of the capabilities, is
//!    answered 400 and not forwarded.
//! 9. A script command (`.../execute/sync`, `.../execute/async`, the legacy
//!    `execute` routes, `appium/execute_driver`) is answered 400 unless its
//!    script is in [`ALLOWED_SCRIPTS`], which is empty. A screen-recording
//!    command ([`REFUSED_RECORDING_COMMANDS`]) is answered 400.
//!
//! An admitted request is forwarded to Appium with the gate base path
//! replaced by Appium's own (upstream) base path, `Host` set to Appium's
//! address, and the token, credentials, forwarding, method-override and
//! hop-by-hop headers removed. A body is forwarded as
//! `application/json; charset=utf-8` ([`FORWARDED_CONTENT_TYPE`]), the only
//! encoding rule 7 admits. In the answer every occurrence of the upstream
//! base path is replaced by the gate base path, and CORS and cookie headers
//! are removed.
//! Each connection carries one request. At most [`MAX_CONNECTIONS`]
//! connections are served at a time, and the last of them serves only the
//! control route. An exchange with Appium is bounded by
//! [`UPSTREAM_DEADLINE`] ([`NEW_SESSION_DEADLINE`] for a new session) and is
//! abandoned when the gate is pointed at another Appium.
//!
//! `POST <gate base path>/ah/restart-appium` is answered by the gate itself
//! (the lifecycle host's restart handler) and never forwarded.
//!
//! The gate is a library here; starting it with a session is the lifecycle
//! host's job.

use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::future::BoxFuture;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::secret_store::{GateSecret, is_base_path};

/// The header carrying the client token.
pub const TOKEN_HEADER: &str = "x-ah-desktop-token";

/// How long a client has to send its header block.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest header block (request line and headers) the gate reads.
pub const MAX_HEADER_BYTES: usize = 16 * 1024;

/// The largest request body the gate accepts.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The largest answer the gate reads from Appium (screenshots are a few
/// MiB); a larger one is answered 502.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;

/// Connections served at a time; further ones wait in the listen backlog.
/// One of them is kept for the control route ([`RESTART_APPIUM_ROUTE`]).
pub const MAX_CONNECTIONS: usize = 32;

/// Headers the gate parses in one request, as many as hyper's HTTP/1 parser
/// accepts; a request with more is closed without an answer.
pub const MAX_HEADERS: usize = 100;

/// After a refusal, the most the gate discards of what the client still
/// sends, and for how long, before it closes: enough for the client to read
/// the answer instead of a connection reset, never a full body.
pub const DRAIN_BYTES: usize = 64 * 1024;
pub const DRAIN_TIME: Duration = Duration::from_millis(100);

/// How long one exchange with Appium may take before the gate answers 504.
pub const UPSTREAM_DEADLINE: Duration = Duration::from_secs(120);

/// The same for a new-session request, which waits for WebDriverAgentMac to
/// start (bounded by `serverStartupTimeout`, at most 300 s).
pub const NEW_SESSION_DEADLINE: Duration = Duration::from_secs(330);

/// How long the gate waits for Appium to accept a connection.
pub const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// New-session capabilities the gate refuses wherever they appear in the
/// capabilities, with any vendor prefix (`appium:`, or any other `<vendor>:`)
/// and compared ASCII case-insensitively.
///
/// Agent Harbor's own Mac2 client sends only `platformName`,
/// `appium:automationName`, `appium:noReset`, `appium:skipAppKill` and
/// `appium:bundleId` (`macos_appium::Mac2Client::create_session`), so every
/// way to launch something other than an already-installed application by
/// bundle id is refused too.
pub const REFUSED_CAPABILITIES: &[&str] = &[
    // Point the driver at another server or port.
    "systemPort",
    "systemHost",
    "webDriverAgentMacUrl",
    "bootstrapRoot",
    // Run a command, a script or another WebDriverAgent build.
    "prerun",
    "postrun",
    "usePrebuiltWDA",
    "prebuiltWDAPath",
    // Launch an application by path or URL, with arguments or environment.
    "app",
    "appPath",
    "arguments",
    "environment",
    "initialDeeplinkUrl",
    // Reveal the server's logs.
    "showServerLogs",
];

/// The only driver a new session may ask for (`automationName`, compared
/// ASCII case-insensitively); absent is admitted.
pub const AUTOMATION_NAME: &str = "Mac2";

/// How deep the gate looks into capabilities; deeper ones are refused.
const MAX_CAPABILITY_DEPTH: usize = 32;

/// Scripts a script command may run. None: Agent Harbor's clients send no
/// script command, and `mobile:` and `macos:` scripts reach what the refused
/// capabilities do (launching applications, with arguments and environment).
pub const ALLOWED_SCRIPTS: &[&str] = &[];

/// Mac2's screen-recording commands (`<session>/appium/<command>`), refused
/// under rule 9 whatever their body (SEC-828): they make the driver run a
/// recorder process.
pub const REFUSED_RECORDING_COMMANDS: &[&str] =
    &["start_recording_screen", "stop_recording_screen"];

/// The `Content-Type` of every body the gate forwards: the gate is the
/// authority on the body's encoding, and rule 7 admits no other (SEC-828).
pub const FORWARDED_CONTENT_TYPE: &str = "application/json; charset=utf-8";

/// The capability bounded rather than refused, in milliseconds.
pub const SERVER_STARTUP_TIMEOUT_CAPABILITY: &str = "serverStartupTimeout";

/// The longest `serverStartupTimeout` admitted: 300 s.
pub const MAX_SERVER_STARTUP_TIMEOUT_MS: u64 = 300_000;

/// The gate's own routes live under `<gate base path>/ah/`; none is forwarded.
const CONTROL_PREFIX: &str = "/ah";

/// The route that asks the lifecycle host to restart Appium.
pub const RESTART_APPIUM_ROUTE: &str = "/ah/restart-appium";

/// The rules of the specification, by number; a refusal is counted under its
/// rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    Framing = 1,
    Host = 2,
    BrowserHeaders = 3,
    Method = 4,
    Token = 5,
    Path = 6,
    Body = 7,
    Capabilities = 8,
    Scripts = 9,
}

impl Rule {
    /// The rule's number in the specification.
    pub fn number(self) -> usize {
        self as usize
    }
}

/// Limits of one gate; [`Default`] is the specification's.
#[derive(Debug, Clone)]
pub struct GateLimits {
    pub header_timeout: Duration,
    pub max_header_bytes: usize,
    pub max_body_bytes: usize,
    pub max_response_bytes: usize,
    /// At least 2: one connection is kept for the control route.
    pub max_connections: usize,
    pub upstream_connect_timeout: Duration,
    pub upstream_deadline: Duration,
    pub new_session_deadline: Duration,
}

impl Default for GateLimits {
    fn default() -> Self {
        Self {
            header_timeout: HEADER_TIMEOUT,
            max_header_bytes: MAX_HEADER_BYTES,
            max_body_bytes: MAX_BODY_BYTES,
            max_response_bytes: MAX_RESPONSE_BYTES,
            max_connections: MAX_CONNECTIONS,
            upstream_connect_timeout: UPSTREAM_CONNECT_TIMEOUT,
            upstream_deadline: UPSTREAM_DEADLINE,
            new_session_deadline: NEW_SESSION_DEADLINE,
        }
    }
}

/// Asks the lifecycle host to restart Appium; `true` when it did.
pub type RestartHandler = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// What a gate is started with.
pub struct GateConfig {
    pub secret: GateSecret,
    pub limits: GateLimits,
    /// The handler of [`RESTART_APPIUM_ROUTE`]; without one the route
    /// answers 503.
    pub restart_appium: Option<RestartHandler>,
}

/// Where admitted requests go: Appium's port on `127.0.0.1` and its
/// upstream base path. `Debug` does not show the base path.
#[derive(Clone)]
pub struct Upstream {
    port: u16,
    base_path: Zeroizing<String>,
}

impl Upstream {
    /// `None` unless `port` is a port and `base_path` is `/ah-<64 hex>`.
    pub fn new(port: u16, base_path: Zeroizing<String>) -> Option<Self> {
        (port != 0 && is_base_path(&base_path)).then_some(Self { port, base_path })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl std::fmt::Debug for Upstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upstream")
            .field("port", &self.port)
            .field("base_path", &"<redacted>")
            .finish()
    }
}

/// The current Appium, and a token cancelled when the gate is pointed
/// elsewhere, which abandons every exchange with the previous one.
struct Current {
    upstream: Option<Upstream>,
    generation: CancellationToken,
}

struct Shared {
    port: u16,
    secret: GateSecret,
    limits: GateLimits,
    upstream: RwLock<Current>,
    restart_appium: Option<RestartHandler>,
    refusals: [AtomicU64; 10],
}

impl Shared {
    fn count(&self, rule: Rule) {
        self.refusals[rule.number()].fetch_add(1, Ordering::Relaxed);
        tracing::debug!(rule = rule.number(), "the desktop gate refused a request");
    }

    fn upstream(&self) -> (Option<Upstream>, CancellationToken) {
        let current = self.upstream.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        (current.upstream.clone(), current.generation.clone())
    }
}

/// A running gate. Dropping it, like [`GateHandle::shutdown`], closes the
/// listener and every open connection.
pub struct GateHandle {
    shared: Arc<Shared>,
    cancel: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
    slots: Slots,
}

impl GateHandle {
    /// The port the gate listens on (on `127.0.0.1`).
    pub fn port(&self) -> u16 {
        self.shared.port
    }

    /// The gate's origin, `http://127.0.0.1:<port>`: not a secret.
    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.shared.port)
    }

    /// Point the gate at a (re)started Appium, or at none (requests are then
    /// answered 503). Exchanges still in flight with the previous one are
    /// abandoned and answered 503.
    pub fn set_upstream(&self, upstream: Option<Upstream>) {
        let mut current =
            self.shared.upstream.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        current.generation.cancel();
        *current = Current {
            upstream,
            generation: CancellationToken::new(),
        };
    }

    /// How many requests the gate refused under `rule`.
    pub fn refusals(&self, rule: Rule) -> u64 {
        self.shared.refusals[rule.number()].load(Ordering::Relaxed)
    }

    /// Close the listener and every open connection, and wait until they are
    /// closed.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        let task = self.task.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        if let Some(task) = task {
            let _ = task.await;
        }
        let general = u32::try_from(self.slots.general_count).unwrap_or(u32::MAX);
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            let _general = self.slots.general.acquire_many(general).await;
            let _control = self.slots.control.acquire().await;
        })
        .await;
    }
}

impl Drop for GateHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Start a gate on `listener`, which must be bound to `127.0.0.1`. The gate
/// forwards nowhere until [`GateHandle::set_upstream`] names Appium.
pub fn start(listener: TcpListener, config: GateConfig) -> io::Result<GateHandle> {
    let address = listener.local_addr()?;
    if address.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the desktop gate listens on 127.0.0.1 only",
        ));
    }
    let max_connections = config.limits.max_connections.max(2);
    let shared = Arc::new(Shared {
        port: address.port(),
        secret: config.secret,
        limits: GateLimits {
            max_connections,
            ..config.limits
        },
        upstream: RwLock::new(Current {
            upstream: None,
            generation: CancellationToken::new(),
        }),
        restart_appium: config.restart_appium,
        refusals: Default::default(),
    });
    let cancel = CancellationToken::new();
    let slots = Slots {
        general: Arc::new(Semaphore::new(max_connections - 1)),
        general_count: max_connections - 1,
        control: Arc::new(Semaphore::new(1)),
    };
    let task = tokio::spawn(accept_loop(
        listener,
        Arc::clone(&shared),
        cancel.clone(),
        slots.clone(),
    ));
    Ok(GateHandle {
        shared,
        cancel,
        task: Mutex::new(Some(task)),
        slots,
    })
}

/// The connection slots: `general_count` for any request, and one kept for
/// the control route, so a restart can be asked for while the others are
/// taken.
#[derive(Clone)]
struct Slots {
    general: Arc<Semaphore>,
    general_count: usize,
    control: Arc<Semaphore>,
}

async fn accept_loop(
    listener: TcpListener,
    shared: Arc<Shared>,
    cancel: CancellationToken,
    slots: Slots,
) {
    loop {
        // A general slot when there is one; the control slot otherwise.
        let (permit, control_only) = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            permit = Arc::clone(&slots.general).acquire_owned() => match permit {
                Ok(permit) => (permit, false),
                Err(_) => return,
            },
            permit = Arc::clone(&slots.control).acquire_owned() => match permit {
                Ok(permit) => (permit, true),
                Err(_) => return,
            },
        };
        let stream = tokio::select! {
            () = cancel.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::debug!(%error, "the desktop gate failed to accept a connection");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        let shared = Arc::clone(&shared);
        let cancel = cancel.clone();
        tokio::spawn(async move {
            let _permit = permit;
            tokio::select! {
                () = cancel.cancelled() => {}
                () = handle_connection(stream, shared, control_only) => {}
            }
        });
    }
}

/// Read the header block: `(head, bytes read after it)`, or `None` when the
/// connection ends first or the block is longer than `max` bytes.
async fn read_head(stream: &mut TcpStream, max: usize) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        let from = buffer.len().saturating_sub(3);
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(at) = find(&buffer[from..], b"\r\n\r\n") {
            let end = from + at + 4;
            if end > max {
                return None;
            }
            let rest = buffer.split_off(end);
            return Some((buffer, rest));
        }
        if buffer.len() > max {
            return None;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(haystack, needle)
}

/// Answer a refusal and close: the client gets the answer and at most
/// [`DRAIN_BYTES`] of what it still sends are discarded, for at most
/// [`DRAIN_TIME`], so closing does not reset the connection before the
/// answer is read.
async fn refuse(stream: &mut TcpStream, status: StatusCode) {
    let _ = stream.write_all(&refusal_bytes(status)).await;
    let _ = stream.shutdown().await;
    let _ = tokio::time::timeout(DRAIN_TIME, async {
        let mut left = DRAIN_BYTES;
        let mut chunk = [0u8; 4096];
        while left > 0 {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => left = left.saturating_sub(n),
            }
        }
    })
    .await;
}

async fn handle_connection(mut stream: TcpStream, shared: Arc<Shared>, control_only: bool) {
    let head = tokio::time::timeout(
        shared.limits.header_timeout,
        read_head(&mut stream, shared.limits.max_header_bytes),
    )
    .await;
    let Ok(Some((head, rest))) = head else {
        shared.count(Rule::Framing);
        return;
    };
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut request = httparse::Request::new(&mut headers);
    let parsed =
        matches!(request.parse(&head), Ok(httparse::Status::Complete(n)) if n == head.len());
    let verdict = if parsed {
        check_head(
            request.method.unwrap_or_default(),
            request.path.unwrap_or_default(),
            request.headers,
            shared.port,
            &shared.secret,
            shared.limits.max_body_bytes,
        )
    } else {
        Verdict::Close(Rule::Framing)
    };
    let admitted = match verdict {
        Verdict::Close(rule) => {
            shared.count(rule);
            return;
        }
        Verdict::Refuse(rule, status) => {
            shared.count(rule);
            refuse(&mut stream, status).await;
            return;
        }
        // The control slot serves only the control route.
        Verdict::Admit(admitted) if control_only && admitted.route != Route::RestartAppium => {
            tracing::debug!("the desktop gate is busy");
            refuse(&mut stream, StatusCode::SERVICE_UNAVAILABLE).await;
            return;
        }
        Verdict::Admit(admitted) => Arc::new(admitted),
    };
    let mut prefix = head;
    prefix.extend_from_slice(&rest);
    let io = TokioIo::new(Rewind {
        prefix,
        position: 0,
        inner: stream,
    });
    let hyper_buffer = shared.limits.max_header_bytes.saturating_mul(2).max(8192);
    let service = hyper::service::service_fn(move |request: Request<Incoming>| {
        let shared = Arc::clone(&shared);
        let admitted = Arc::clone(&admitted);
        // `None` closes the connection without an answer: hyper writes
        // nothing for a request whose service fails.
        async move {
            serve_admitted(request, &admitted, &shared)
                .await
                .ok_or_else(|| io::Error::other("closed without an answer"))
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .header_read_timeout(None::<Duration>)
        .max_buf_size(hyper_buffer)
        .serve_connection(io, service)
        .await;
}

/// What the header block decides. No `Debug`: an admitted target carries the
/// gate base path.
#[derive(PartialEq, Eq)]
enum Verdict {
    /// Close the connection without an answer.
    Close(Rule),
    /// Answer `status` and close.
    Refuse(Rule, StatusCode),
    /// Serve the request.
    Admit(Admitted),
}

#[derive(Clone, PartialEq, Eq)]
struct Admitted {
    method: String,
    target: String,
    route: Route,
}

#[derive(Clone, PartialEq, Eq)]
enum Route {
    /// Forward to Appium: the path after the gate base path (empty or
    /// starting with `/`), and the query.
    Forward { rest: String, query: Option<String> },
    /// [`RESTART_APPIUM_ROUTE`].
    RestartAppium,
}

fn values<'b>(headers: &[httparse::Header<'b>], name: &str) -> Vec<&'b [u8]> {
    headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case(name))
        .map(|h| h.value)
        .collect()
}

fn has_header(headers: &[httparse::Header<'_>], name: &str) -> bool {
    headers.iter().any(|h| h.name.eq_ignore_ascii_case(name))
}

fn starts_with_ignore_case(value: &str, prefix: &str) -> bool {
    value.len() >= prefix.len()
        && value.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// A request header only a browser sends (rule 3).
fn is_browser_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("origin")
        || starts_with_ignore_case(name, "sec-fetch-")
        || starts_with_ignore_case(name, "access-control-request-")
}

/// Whether `presented` is the client token, compared in constant time.
fn token_matches(presented: &[u8], token: &str) -> bool {
    presented.ct_eq(token.as_bytes()).into()
}

/// The length a `Content-Length` value declares, when it is plain digits.
fn declared_length(value: &[u8]) -> Option<u64> {
    if value.is_empty() || value.len() > 19 || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

/// Rule 7: the declared encoding of a body is JSON in UTF-8, the encoding the
/// gate parses (rule 8) and forwards ([`FORWARDED_CONTENT_TYPE`]): exactly one
/// `Content-Type` that [`is_json_utf8`] admits, and no `Content-Encoding`
/// other than `identity`.
fn body_encoding_ok(headers: &[httparse::Header<'_>]) -> bool {
    let identity = values(headers, "content-encoding")
        .iter()
        .all(|value| value.trim_ascii().eq_ignore_ascii_case(b"identity"));
    let types = values(headers, "content-type");
    identity && types.len() == 1 && is_json_utf8(types[0])
}

/// `application/json` (media type compared ASCII case-insensitively), with
/// no parameter or only `charset=utf-8` (the value compared ASCII
/// case-insensitively, optionally quoted), whitespace allowed around `;`.
fn is_json_utf8(value: &[u8]) -> bool {
    let Ok(value) = std::str::from_utf8(value) else {
        return false;
    };
    let mut parts = value.split(';').map(str::trim);
    let media_ok = parts.next().is_some_and(|media| media.eq_ignore_ascii_case("application/json"));
    let charset_ok = match (parts.next(), parts.next()) {
        (None, _) => true,
        (Some(parameter), None) => parameter.split_once('=').is_some_and(|(name, charset)| {
            let charset = charset
                .strip_prefix('"')
                .and_then(|quoted| quoted.strip_suffix('"'))
                .unwrap_or(charset);
            name.eq_ignore_ascii_case("charset") && charset.eq_ignore_ascii_case("utf-8")
        }),
        _ => false,
    };
    media_ok && charset_ok
}

/// Rules 1–7 on the header block, in the specification's order.
fn check_head(
    method: &str,
    target: &str,
    headers: &[httparse::Header<'_>],
    port: u16,
    secret: &GateSecret,
    max_body: usize,
) -> Verdict {
    // 1. Framing: one way to find the body's end.
    let lengths = values(headers, "content-length");
    let encodings = values(headers, "transfer-encoding");
    let chunked_only = encodings.len() == 1 && encodings[0].eq_ignore_ascii_case(b"chunked");
    let framing_ok = match (lengths.len(), encodings.len()) {
        (0, 0) => true,
        (1, 0) => declared_length(lengths[0]).is_some(),
        (0, 1) => chunked_only,
        _ => false,
    };
    if !framing_ok {
        return Verdict::Close(Rule::Framing);
    }

    // 2. Host: exactly one, the gate's own loopback address.
    let hosts = values(headers, "host");
    let host_ok = hosts.len() == 1 && {
        let host = hosts[0];
        host.eq_ignore_ascii_case(format!("127.0.0.1:{port}").as_bytes())
            || host.eq_ignore_ascii_case(format!("localhost:{port}").as_bytes())
    };
    if !host_ok {
        return Verdict::Refuse(Rule::Host, StatusCode::FORBIDDEN);
    }

    // 3. No browser request headers.
    if headers.iter().any(|h| is_browser_header(h.name)) {
        return Verdict::Refuse(Rule::BrowserHeaders, StatusCode::FORBIDDEN);
    }

    // 4. GET, POST or DELETE, and no upgrade.
    let method_ok = matches!(method, "GET" | "POST" | "DELETE");
    if !method_ok || has_header(headers, "upgrade") {
        return Verdict::Refuse(Rule::Method, StatusCode::FORBIDDEN);
    }

    // 5. The client token: exactly one, equal. A missing and a wrong token
    // get the same answer, before anything about the path is decided.
    let tokens = values(headers, TOKEN_HEADER);
    let token_ok = tokens.len() == 1 && token_matches(tokens[0], secret.token());
    if !token_ok {
        return Verdict::Refuse(Rule::Token, StatusCode::FORBIDDEN);
    }

    // 6. Only paths under the gate base path.
    let Some(route) = route(target, secret.base_path()) else {
        return Verdict::Refuse(Rule::Path, StatusCode::NOT_FOUND);
    };
    if route == Route::RestartAppium && method != "POST" {
        return Verdict::Refuse(Rule::Path, StatusCode::NOT_FOUND);
    }

    // 7. A declared body longer than the cap is refused before it is read.
    let too_long = lengths
        .first()
        .and_then(|value| declared_length(value))
        .is_some_and(|length| length > max_body as u64);
    if too_long {
        return Verdict::Refuse(Rule::Body, StatusCode::PAYLOAD_TOO_LARGE);
    }
    // 7. A request that declares a body (a nonzero length, or chunked)
    // declares it as JSON in UTF-8, without a content coding.
    let declares_body = chunked_only
        || lengths
            .first()
            .and_then(|value| declared_length(value))
            .is_some_and(|length| length > 0);
    if declares_body && !body_encoding_ok(headers) {
        return Verdict::Refuse(Rule::Body, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    Verdict::Admit(Admitted {
        method: method.to_string(),
        target: target.to_string(),
        route,
    })
}

/// Rule 6: the route of an origin-form `target` under `base`, or `None`.
fn route(target: &str, base: &str) -> Option<Route> {
    if !target.starts_with('/') || !target.is_ascii() || target.contains('#') {
        return None;
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query.to_string())),
        None => (target, None),
    };
    let rest = path.strip_prefix(base)?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    if path.contains('\\') {
        return None;
    }
    if rest
        .split('/')
        .skip(1)
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return None;
    }
    let lower = path.to_ascii_lowercase();
    if ["%2f", "%5c", "%2e", "%00"].iter().any(|encoded| lower.contains(encoded)) {
        return None;
    }
    if rest == CONTROL_PREFIX || rest.starts_with("/ah/") {
        return (rest == RESTART_APPIUM_ROUTE).then_some(Route::RestartAppium);
    }
    Some(Route::Forward {
        rest: rest.to_string(),
        query,
    })
}

/// Whether `rest` is the new-session route, as Appium matches routes
/// (case-insensitively, after percent-decoding).
fn is_new_session(method: &str, rest: &str) -> bool {
    method == "POST"
        && urlencoding::decode_binary(rest.as_bytes()).eq_ignore_ascii_case(b"/session")
}

/// Rule 8: whether a new-session body may be forwarded. Every key at every
/// depth of `capabilities`, `desiredCapabilities` and `requiredCapabilities`
/// is checked, not only the W3C slots, so no nesting (`appium:options`, a
/// key directly under `capabilities`) carries a refused capability past it.
fn capabilities_allowed(body: &[u8]) -> bool {
    use serde_json::Value;
    let Ok(Value::Object(request)) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    // The W3C slots must have their W3C types.
    if let Some(capabilities) = request.get("capabilities") {
        let Value::Object(w3c) = capabilities else {
            return false;
        };
        if w3c.get("alwaysMatch").is_some_and(|always| !always.is_object()) {
            return false;
        }
        let first_ok = match w3c.get("firstMatch") {
            None => true,
            Some(Value::Array(entries)) => entries.iter().all(Value::is_object),
            Some(_) => false,
        };
        if !first_ok {
            return false;
        }
    }
    [
        "capabilities",
        "desiredCapabilities",
        "requiredCapabilities",
    ]
    .iter()
    .filter_map(|root| request.get(*root))
    .all(|value| capability_value_allowed(value, 0))
}

fn capability_value_allowed(value: &serde_json::Value, depth: usize) -> bool {
    if depth > MAX_CAPABILITY_DEPTH {
        return false;
    }
    match value {
        serde_json::Value::Object(map) => map.iter().all(|(key, value)| {
            capability_allowed(key, value) && capability_value_allowed(value, depth + 1)
        }),
        serde_json::Value::Array(items) => {
            items.iter().all(|item| capability_value_allowed(item, depth + 1))
        }
        _ => true,
    }
}

/// One capability: its name without any vendor prefix, compared ASCII
/// case-insensitively.
fn capability_allowed(key: &str, value: &serde_json::Value) -> bool {
    let name = key.rsplit_once(':').map_or(key, |(_, name)| name);
    if REFUSED_CAPABILITIES.iter().any(|refused| refused.eq_ignore_ascii_case(name)) {
        return false;
    }
    if name.eq_ignore_ascii_case("automationName") {
        return value
            .as_str()
            .is_some_and(|driver| driver.eq_ignore_ascii_case(AUTOMATION_NAME));
    }
    if name.eq_ignore_ascii_case(SERVER_STARTUP_TIMEOUT_CAPABILITY) {
        let bounded = value.as_f64().is_some_and(|ms| {
            ms.is_finite() && (0.0..=MAX_SERVER_STARTUP_TIMEOUT_MS as f64).contains(&ms)
        });
        if !bounded {
            return false;
        }
    }
    true
}

/// Whether `rest` names a script command, as Appium matches routes
/// (case-insensitively, after percent-decoding): the segment after the
/// session id starts with `execute` (`execute/sync`, `execute/async`, the
/// legacy `execute` and `execute_async`), or is `appium` followed by one that
/// does (`appium/execute_driver`).
fn is_script_command(rest: &str) -> bool {
    let decoded = urlencoding::decode_binary(rest.as_bytes()).to_ascii_lowercase();
    let segments: Vec<&[u8]> = decoded.split(|byte| *byte == b'/').skip(1).collect();
    match segments.as_slice() {
        [session, _id, command, rest @ ..] if *session == b"session" => {
            command.starts_with(b"execute")
                || (*command == b"appium"
                    && rest.first().is_some_and(|next| next.starts_with(b"execute")))
        }
        _ => false,
    }
}

/// Whether `rest` names a screen-recording command
/// ([`REFUSED_RECORDING_COMMANDS`] after `appium`), matched as
/// [`is_script_command`] matches.
fn is_recording_command(rest: &str) -> bool {
    let decoded = urlencoding::decode_binary(rest.as_bytes()).to_ascii_lowercase();
    let segments: Vec<&[u8]> = decoded.split(|byte| *byte == b'/').skip(1).collect();
    match segments.as_slice() {
        [session, _id, appium, command, ..] if *session == b"session" && *appium == b"appium" => {
            REFUSED_RECORDING_COMMANDS.iter().any(|refused| refused.as_bytes() == *command)
        }
        _ => false,
    }
}

/// Rule 9: whether a script command's body names an allowed script.
fn script_allowed(method: &str, body: &[u8]) -> bool {
    let Ok(serde_json::Value::Object(request)) = serde_json::from_slice::<serde_json::Value>(body)
    else {
        return false;
    };
    method == "POST"
        && request
            .get("script")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|script| ALLOWED_SCRIPTS.contains(&script))
}

/// Request headers never forwarded to Appium (`Host`, `Content-Length` and
/// `Content-Type` are set by the gate).
const STRIPPED_REQUEST_HEADERS: &[&str] = &[
    TOKEN_HEADER,
    "cookie",
    "authorization",
    "proxy-authorization",
    "forwarded",
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
    "host",
    "content-length",
    "content-type",
    "content-encoding",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
    "expect",
    "accept-encoding",
];

/// Response headers never passed back to a client (`Content-Length` is set
/// by the gate).
const STRIPPED_RESPONSE_HEADERS: &[&str] = &[
    "set-cookie",
    "set-cookie2",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
];

/// The header names a `Connection` header nominates as hop-by-hop.
fn nominated(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

fn strip_request_header(name: &str, nominated: &[String]) -> bool {
    STRIPPED_REQUEST_HEADERS.contains(&name)
        || name.starts_with("x-forwarded-")
        || nominated.iter().any(|n| n == name)
}

fn strip_response_header(name: &str, nominated: &[String]) -> bool {
    STRIPPED_RESPONSE_HEADERS.contains(&name)
        || name.starts_with("access-control-")
        || nominated.iter().any(|n| n == name)
}

/// `haystack` with every occurrence of `from` replaced by `to`.
fn replace_all(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    if from.is_empty() {
        return haystack.to_vec();
    }
    let mut out = Vec::with_capacity(haystack.len());
    let mut last = 0;
    for at in memchr::memmem::find_iter(haystack, from) {
        out.extend_from_slice(&haystack[last..at]);
        out.extend_from_slice(to);
        last = at + from.len();
    }
    out.extend_from_slice(&haystack[last..]);
    out
}

fn reason(status: StatusCode) -> &'static str {
    status.canonical_reason().unwrap_or("Error")
}

/// A refusal written by the gate itself: status, a short plain-text body, no
/// CORS header, `Connection: close`.
fn refusal_bytes(status: StatusCode) -> Vec<u8> {
    let body = format!("{}\n", reason(status).to_ascii_lowercase());
    format!(
        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        status.as_u16(),
        reason(status),
        body.len()
    )
    .into_bytes()
}

/// An answer made by the gate (not Appium's).
fn plain(status: StatusCode) -> Response<Full<Bytes>> {
    let body = if status == StatusCode::NO_CONTENT {
        Bytes::new()
    } else {
        Bytes::from(format!("{}\n", reason(status).to_ascii_lowercase()))
    };
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    response
}

/// The answer to an admitted request; `None` closes the connection without
/// one.
async fn serve_admitted(
    request: Request<Incoming>,
    admitted: &Admitted,
    shared: &Shared,
) -> Option<Response<Full<Bytes>>> {
    // hyper parses the header block the gate admitted, so the two agree on
    // the request. Should they differ, the connection is closed without an
    // answer, as rule 1 closes it.
    if request.method().as_str() != admitted.method || request.uri().to_string() != admitted.target
    {
        shared.count(Rule::Framing);
        return None;
    }
    Some(answer_admitted(request, admitted, shared).await)
}

async fn answer_admitted(
    request: Request<Incoming>,
    admitted: &Admitted,
    shared: &Shared,
) -> Response<Full<Bytes>> {
    let (parts, body) = request.into_parts();
    let body = match Limited::new(body, shared.limits.max_body_bytes).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) if error.downcast_ref::<LengthLimitError>().is_some() => {
            shared.count(Rule::Body);
            return plain(StatusCode::PAYLOAD_TOO_LARGE);
        }
        Err(_) => return plain(StatusCode::BAD_REQUEST),
    };
    match &admitted.route {
        Route::RestartAppium => match &shared.restart_appium {
            None => plain(StatusCode::SERVICE_UNAVAILABLE),
            // A task of its own, so a client that disconnects cannot stop a
            // restart halfway.
            Some(restart) => match tokio::spawn(restart()).await {
                Ok(true) => plain(StatusCode::NO_CONTENT),
                _ => plain(StatusCode::INTERNAL_SERVER_ERROR),
            },
        },
        Route::Forward { rest, query } => {
            let new_session = is_new_session(&admitted.method, rest);
            if new_session && !capabilities_allowed(&body) {
                shared.count(Rule::Capabilities);
                return plain(StatusCode::BAD_REQUEST);
            }
            if is_recording_command(rest) {
                shared.count(Rule::Scripts);
                return plain(StatusCode::BAD_REQUEST);
            }
            if is_script_command(rest) && !script_allowed(&admitted.method, &body) {
                shared.count(Rule::Scripts);
                return plain(StatusCode::BAD_REQUEST);
            }
            let deadline = if new_session {
                shared.limits.new_session_deadline
            } else {
                shared.limits.upstream_deadline
            };
            match forward(&parts, body, rest, query.as_deref(), shared, deadline).await {
                Ok(response) => response,
                Err(status) => plain(status),
            }
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn forward(
    parts: &hyper::http::request::Parts,
    body: Bytes,
    rest: &str,
    query: Option<&str>,
    shared: &Shared,
    deadline: Duration,
) -> Result<Response<Full<Bytes>>, StatusCode> {
    let (upstream, generation) = shared.upstream();
    let upstream = upstream.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut target = Zeroizing::new(String::with_capacity(
        upstream.base_path.len() + rest.len() + 1,
    ));
    target.push_str(&upstream.base_path);
    target.push_str(rest);
    if let Some(query) = query {
        target.push('?');
        target.push_str(query);
    }
    let mut builder = Request::builder().method(parts.method.clone()).uri(target.as_str());
    let hop = nominated(&parts.headers);
    for (name, value) in &parts.headers {
        if !strip_request_header(name.as_str(), &hop) {
            builder = builder.header(name, value);
        }
    }
    // The body as rule 7 admitted it: JSON in UTF-8, without a content
    // coding, whatever the client's own header spelled.
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, FORWARDED_CONTENT_TYPE);
    }
    let upstream_request = builder
        .header(header::HOST, format!("127.0.0.1:{}", upstream.port))
        .header(header::ACCEPT_ENCODING, "identity")
        .body(Full::new(body))
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    let exchange = async {
        let stream = tokio::time::timeout(
            shared.limits.upstream_connect_timeout,
            TcpStream::connect((Ipv4Addr::LOCALHOST, upstream.port)),
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let _connection = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let response = sender
            .send_request(upstream_request)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let (parts, body) = response.into_parts();
        let body = Limited::new(body, shared.limits.max_response_bytes)
            .collect()
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?
            .to_bytes();
        Ok::<_, StatusCode>((parts, body))
    };
    // Bounded in time, and abandoned when the gate is pointed elsewhere.
    let (parts, body) = tokio::select! {
        () = generation.cancelled() => return Err(StatusCode::SERVICE_UNAVAILABLE),
        exchanged = tokio::time::timeout(deadline, exchange) => {
            exchanged.map_err(|_| StatusCode::GATEWAY_TIMEOUT)??
        }
    };

    let from = upstream.base_path.as_bytes();
    let to = shared.secret.base_path().as_bytes();
    let mut answer = Response::new(Full::new(Bytes::from(replace_all(&body, from, to))));
    *answer.status_mut() = parts.status;
    let hop = nominated(&parts.headers);
    for (name, value) in &parts.headers {
        if strip_response_header(name.as_str(), &hop) {
            continue;
        }
        if let Ok(value) = HeaderValue::from_bytes(&replace_all(value.as_bytes(), from, to)) {
            answer.headers_mut().append(name.clone(), value);
        }
    }
    answer
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
    Ok(answer)
}

/// The connection, with the bytes the gate already read in front.
struct Rewind {
    prefix: Vec<u8>,
    position: usize,
    inner: TcpStream,
}

impl AsyncRead for Rewind {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.position < this.prefix.len() {
            let n = (this.prefix.len() - this.position).min(buf.remaining());
            buf.put_slice(&this.prefix[this.position..this.position + n]);
            this.position += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for Rewind {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests;
