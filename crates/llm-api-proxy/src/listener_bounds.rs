// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounds of the forwarding proxy's listener (`llm-api-proxy proxy`;
//! `specs/Remote-LLM-Proxy.md` § "Client authentication of the forwarding
//! proxy", "Listener bounds").
//!
//! [`serve`] serves a router the way [`axum::serve`] does, with what its
//! connections can hold of the listener bounded by [`ForwardingLimits`]. The
//! default values are those of the `serve-remote` listener
//! ([`crate::remote::ListenerLimits`]) wherever both have the bound.
//!
//! # Admission
//!
//! A request is *admitted* when the client authentication lets it through
//! ([`admit_request`], the layer just inside
//! [`crate::client_auth::require_client_credential`]). Without client
//! authentication, on a loopback listener, that is a request to any route
//! but the admin ones. Each request is judged on its own: what a connection
//! may do depends on its admitted requests only, never on its others.
//!
//! - Until its first admitted request, a connection holds one of
//!   [`ForwardingLimits::max_unadmitted_connections`] slots, must send its
//!   first request head within [`ForwardingLimits::request_head_timeout`],
//!   and is closed [`ForwardingLimits::unadmitted_timeout`] after that head
//!   whatever it does.
//! - After that it is closed when it has had no admitted request open for
//!   [`ForwardingLimits::idle_timeout`]. While one is open, from its
//!   admission until its answer's body ends, no deadline applies to the
//!   connection, so a streamed answer lasts as long as it needs. A
//!   WebSocket over HTTP/1.1 is the connection from then on. A tunnel over
//!   HTTP/2 is one of its requests, which the tunnel's handler keeps open
//!   ([`HeldRequest`]).
//! - A request that is not admitted (refused, or a public or admin route)
//!   moves no deadline. Over HTTP/1.x it is answered `connection: close`,
//!   on any connection.
//! - A request's body must arrive within
//!   [`ForwardingLimits::request_read_timeout`] of its head (`408`). That is
//!   a limit on the whole body: every route reads its body to the end before
//!   it answers. A route that reads one as a stream needs a limit on the time
//!   between two pieces instead.
//! - Every connection, upgraded ones included, holds one of
//!   [`ForwardingLimits::max_connections`] slots until its socket closes.
//!
//! The slots are the listener's, shared by all its clients, and count
//! connections, not the requests that an HTTP/2 connection carries at once.
//! Each needs descriptors, so [`ForwardingLimits::within_descriptor_limit`]
//! fits them to the process's limit. A connection over either number of slots
//! is closed at accept. A deadline that passes with no request to answer
//! closes the connection without an answer.
//!
//! # How it works
//!
//! The server underneath has no deadline for a request head, so the bounds
//! live in the socket it reads: [`BoundedIo`] fails its reads and writes
//! once the connection's deadline has passed, which ends the connection. The
//! layers tell the connection what its requests do: [`serve`] adds the
//! outermost, which knows when a request starts and its answer ends, and
//! [`admit_request`] is the one that knows it was admitted.

use std::future::Future as _;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::http::{HeaderValue, Method, StatusCode, Version, header};
use axum::middleware::Next;
use axum::response::{IntoResponse as _, Response};
use axum::serve::{IncomingStream, Listener};
use futures::task::AtomicWaker;
use hyper::body::{Body as HttpBody, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, Sleep};

use crate::remote::ListenerLimits;

/// What connections can hold of the forwarding proxy's listener (module
/// documentation). [`Default`] is what the `proxy` command runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardingLimits {
    /// How long a new connection may take to send its first request head.
    pub request_head_timeout: Duration,
    /// How long a connection without an admitted request stays open after its
    /// first request head, however many requests it sends.
    pub unadmitted_timeout: Duration,
    /// How long a client may take to send a request's body after its head.
    pub request_read_timeout: Duration,
    /// How long a connection may have no admitted request open after its
    /// last one ended, the next request's head included.
    pub idle_timeout: Duration,
    /// Connections accepted but not admitted yet, at most.
    pub max_unadmitted_connections: usize,
    /// Connections open at once, at most, admitted or not.
    pub max_connections: usize,
}

impl ForwardingLimits {
    /// Default time to answer a connection that is not admitted: the public
    /// and admin routes and refusals answer at once.
    pub const DEFAULT_UNADMITTED_TIMEOUT: Duration = Duration::from_secs(30);
    /// Default idle time: longer than HTTP client pools usually keep an
    /// unused connection (90 s for reqwest and Go), so it is the client that
    /// closes it, not the proxy under a request being sent.
    pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
}

/// Fitting the connection slots to the process's descriptor limit.
#[cfg(any(unix, test))]
impl ForwardingLimits {
    /// Descriptors a served connection needs: its socket and one to a
    /// provider or a local backend.
    const DESCRIPTORS_PER_CONNECTION: u64 = 2;
    /// Descriptors kept for everything else the process has open (its
    /// listeners, logs and stores), and for closing connections over the cap.
    const RESERVED_DESCRIPTORS: u64 = 128;

    /// The descriptors that every connection slot needs, the reserve
    /// included.
    fn needed_descriptors(&self) -> u64 {
        (self.max_connections as u64)
            .saturating_mul(Self::DESCRIPTORS_PER_CONNECTION)
            .saturating_add(Self::RESERVED_DESCRIPTORS)
    }

    /// These limits with the connection slots `descriptors` suffice for.
    /// When there are fewer than wanted, at most half are for connections
    /// not admitted yet, so clients that are served keep a share.
    fn fitted_to(mut self, descriptors: u64) -> Self {
        if descriptors >= self.needed_descriptors() {
            return self;
        }
        let fitting = descriptors.saturating_sub(Self::RESERVED_DESCRIPTORS)
            / Self::DESCRIPTORS_PER_CONNECTION;
        // Below `max_connections`, so it fits; two, one of each kind, is the
        // least that serves at all.
        self.max_connections = usize::try_from(fitting).unwrap_or(usize::MAX).max(2);
        self.max_unadmitted_connections =
            self.max_unadmitted_connections.min(self.max_connections / 2);
        self
    }
}

impl ForwardingLimits {
    /// Raise this process's soft descriptor limit as far as the connection
    /// slots need and the hard limit allows. Where that is too little, the
    /// slots are lowered to fit, with one WARN
    /// (`llm_proxy_slots_lowered`).
    #[cfg(unix)]
    pub fn within_descriptor_limit(self) -> Self {
        use crate::remote::fd_limit;
        // A limit that cannot be raised is used as it is.
        let raised = fd_limit::raise_soft_limit_to(self.needed_descriptors());
        let limit = match fd_limit::current() {
            Ok(limit) => limit,
            Err(error) => {
                tracing::warn!(%error, "the descriptor limit is unknown; the connection slots stay");
                return self;
            }
        };
        let fitted = self.fitted_to(limit.soft);
        if fitted != self {
            crate::log_events::log_slots_lowered(
                limit.soft,
                self.needed_descriptors(),
                fitted.max_connections,
                fitted.max_unadmitted_connections,
                raised.err().as_ref(),
            );
        }
        fitted
    }

    /// Windows has no descriptor limit to fit to.
    #[cfg(not(unix))]
    pub fn within_descriptor_limit(self) -> Self {
        self
    }
}

impl Default for ForwardingLimits {
    fn default() -> Self {
        Self {
            request_head_timeout: ListenerLimits::DEFAULT_REQUEST_HEAD_TIMEOUT,
            unadmitted_timeout: Self::DEFAULT_UNADMITTED_TIMEOUT,
            request_read_timeout: ListenerLimits::DEFAULT_REQUEST_READ_TIMEOUT,
            idle_timeout: Self::DEFAULT_IDLE_TIMEOUT,
            max_unadmitted_connections: ListenerLimits::DEFAULT_MAX_PRE_AUTH_CONNECTIONS,
            max_connections: ListenerLimits::DEFAULT_MAX_OPEN_REQUESTS,
        }
    }
}

/// Serve `app` on `listener` within `limits`, with each client's address as
/// `ConnectInfo<SocketAddr>`. `app` carries [`admit_request`] inside its
/// client authentication; without that layer no request is ever admitted.
pub async fn serve(listener: TcpListener, app: Router, limits: ForwardingLimits) -> io::Result<()> {
    let app = app.layer(axum::middleware::from_fn(track_request));
    axum::serve(
        BoundedListener::new(listener, limits),
        app.into_make_service_with_connect_info::<ClientConnection>(),
    )
    .await
}

/// Layer inside the client authentication: a request that gets here is
/// admitted.
pub async fn admit_request(request: Request, next: Next) -> Response {
    if let Some(TrackedRequest(tracked)) = request.extensions().get() {
        tracked.admit();
    }
    next.run(request).await
}

/// The connection `request` arrived on; `None` when [`serve`] does not serve
/// it.
fn connection_of(request: &Request) -> Option<Arc<Connection>> {
    request
        .extensions()
        .get::<ConnectInfo<ClientConnection>>()
        .map(|ConnectInfo(connection)| connection.0.clone())
}

/// The outermost layer: marks a request open on its connection until its
/// answer's body ends, bounds the time its body takes, and gives the inner
/// layers the client's address.
async fn track_request(mut request: Request, next: Next) -> Response {
    let Some(connection) = connection_of(&request) else {
        return next.run(request).await;
    };
    let limits = connection.limits;
    let open = Arc::new(OpenRequest::begin(connection.clone()));
    let tracked = open.0.clone();
    request.extensions_mut().insert(ConnectInfo(connection.peer));
    request.extensions_mut().insert(TrackedRequest(tracked.clone()));
    let http1 = request.version() < Version::HTTP_2;
    if !http1 && request.method() == Method::CONNECT {
        request.extensions_mut().insert(HeldRequest {
            _open: open.clone(),
        });
    }
    let body_timed_out = Arc::new(AtomicBool::new(false));
    let request = request.map(|body| {
        if HttpBody::is_end_stream(&body) {
            return body;
        }
        Body::new(TimedBody {
            inner: body,
            deadline: Box::pin(tokio::time::sleep(limits.request_read_timeout)),
            timed_out: body_timed_out.clone(),
        })
    });

    let mut response = next.run(request).await;
    // The handler saw a body it could not read; say why it could not.
    if body_timed_out.load(Ordering::Relaxed) && !response.status().is_success() {
        response = (
            StatusCode::REQUEST_TIMEOUT,
            "the request body did not arrive in time",
        )
            .into_response();
        if http1 {
            close_after(&mut response);
        }
    }
    // Over HTTP/1.1 only: there the whole connection becomes the WebSocket.
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        connection.update(|state, _| state.upgraded = true);
    } else if http1 && !tracked.is_admitted() {
        close_after(&mut response);
    }
    response.map(|body| {
        Body::new(TrackedBody {
            inner: body,
            _open: open,
        })
    })
}

/// Have the server close the connection once `response` is sent.
fn close_after(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
}

/// What a connection is doing, and until when it may go on.
#[derive(Debug)]
struct ConnectionState {
    /// Whether it sent a request head yet.
    requested: bool,
    /// Whether it carries another protocol (a WebSocket) now.
    upgraded: bool,
    /// Its admitted requests that are still open.
    open_admitted: usize,
    /// When the connection is closed; `None` while nothing limits it.
    deadline: Option<Instant>,
    /// Its slot among the connections not admitted yet, until its first
    /// admitted request.
    unadmitted_slot: Option<OwnedSemaphorePermit>,
}

impl ConnectionState {
    fn new(limits: &ForwardingLimits, now: Instant, slot: Option<OwnedSemaphorePermit>) -> Self {
        Self {
            requested: false,
            upgraded: false,
            open_admitted: 0,
            deadline: Some(now + limits.request_head_timeout),
            unadmitted_slot: slot,
        }
    }

    /// A request head arrived. Only the connection's first one moves its
    /// deadline: a later request moves it when it is admitted, if it is.
    fn begin_request(&mut self, limits: &ForwardingLimits, now: Instant) {
        if !self.requested {
            self.requested = true;
            self.deadline = Some(now + limits.unadmitted_timeout);
        }
    }

    /// An open request passed the client authentication.
    fn admit_request(&mut self) {
        self.open_admitted += 1;
        self.deadline = None;
        self.unadmitted_slot = None;
    }

    /// An admitted request's answer ended, or its client went away. The end
    /// of any other request changes nothing.
    fn end_admitted_request(&mut self, limits: &ForwardingLimits, now: Instant) {
        self.open_admitted = self.open_admitted.saturating_sub(1);
        if self.open_admitted == 0 && !self.upgraded {
            self.deadline = Some(now + limits.idle_timeout);
        }
    }
}

/// One accepted connection, shared by its socket and its requests.
struct Connection {
    peer: SocketAddr,
    limits: ForwardingLimits,
    state: Mutex<ConnectionState>,
    /// The task that drives the socket, to notice a new deadline.
    socket_task: AtomicWaker,
}

impl Connection {
    fn lock(&self) -> MutexGuard<'_, ConnectionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Change the state and have the socket look at its deadline again.
    fn update(&self, change: impl FnOnce(&mut ConnectionState, &ForwardingLimits)) {
        change(&mut self.lock(), &self.limits);
        self.socket_task.wake();
    }
}

/// The connection of a request, as its `ConnectInfo`.
#[derive(Clone)]
struct ClientConnection(Arc<Connection>);

impl Connected<IncomingStream<'_, BoundedListener>> for ClientConnection {
    fn connect_info(stream: IncomingStream<'_, BoundedListener>) -> Self {
        Self(stream.io().connection.clone())
    }
}

/// One request and whether it was admitted. Keeps nothing open.
struct RequestAdmission {
    connection: Arc<Connection>,
    admitted: AtomicBool,
}

impl RequestAdmission {
    fn admit(&self) {
        if !self.admitted.swap(true, Ordering::AcqRel) {
            self.connection.update(|state, _| state.admit_request());
        }
    }

    fn is_admitted(&self) -> bool {
        self.admitted.load(Ordering::Acquire)
    }
}

/// The request's own [`RequestAdmission`], as an extension for
/// [`admit_request`].
#[derive(Clone)]
struct TrackedRequest(Arc<RequestAdmission>);

/// A request open on its connection until this is dropped.
struct OpenRequest(Arc<RequestAdmission>);

impl OpenRequest {
    fn begin(connection: Arc<Connection>) -> Self {
        connection.update(|state, limits| state.begin_request(limits, Instant::now()));
        Self(Arc::new(RequestAdmission {
            connection,
            admitted: AtomicBool::new(false),
        }))
    }
}

impl Drop for OpenRequest {
    fn drop(&mut self) {
        if self.0.is_admitted() {
            self.0
                .connection
                .update(|state, limits| state.end_admitted_request(limits, Instant::now()));
        }
    }
}

/// Keeps an HTTP/2 `CONNECT` request open until it is dropped: an extension
/// of such a request. Its answer ends at once while the tunnel it opened goes
/// on, so the tunnel's handler holds this for as long as the tunnel lives;
/// otherwise the connection counts as idle meanwhile. Not needed over
/// HTTP/1.1, where an upgraded connection carries nothing else.
#[derive(Clone)]
pub struct HeldRequest {
    _open: Arc<OpenRequest>,
}

/// An answer's body, which keeps its request open until it is dropped: when
/// it was sent, or the client went away.
struct TrackedBody {
    inner: Body,
    _open: Arc<OpenRequest>,
}

impl HttpBody for TrackedBody {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        HttpBody::poll_frame(Pin::new(&mut self.inner), cx)
    }

    fn is_end_stream(&self) -> bool {
        HttpBody::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> SizeHint {
        HttpBody::size_hint(&self.inner)
    }
}

/// A request's body, which fails once its deadline passed.
struct TimedBody {
    inner: Body,
    deadline: Pin<Box<Sleep>>,
    timed_out: Arc<AtomicBool>,
}

impl HttpBody for TimedBody {
    type Data = bytes::Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if let Poll::Ready(frame) = HttpBody::poll_frame(Pin::new(&mut self.inner), cx) {
            return Poll::Ready(frame);
        }
        ready!(self.deadline.as_mut().poll(cx));
        self.timed_out.store(true, Ordering::Relaxed);
        Poll::Ready(Some(Err(axum::Error::new(io::Error::new(
            io::ErrorKind::TimedOut,
            "the request body did not arrive in time",
        )))))
    }

    fn is_end_stream(&self) -> bool {
        HttpBody::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> SizeHint {
        HttpBody::size_hint(&self.inner)
    }
}

/// Accepts connections while there are slots for them.
struct BoundedListener {
    listener: TcpListener,
    limits: ForwardingLimits,
    unadmitted: Arc<Semaphore>,
    connections: Arc<Semaphore>,
}

impl BoundedListener {
    fn new(listener: TcpListener, limits: ForwardingLimits) -> Self {
        Self {
            listener,
            limits,
            unadmitted: Arc::new(Semaphore::new(limits.max_unadmitted_connections)),
            connections: Arc::new(Semaphore::new(limits.max_connections)),
        }
    }
}

impl Listener for BoundedListener {
    type Io = BoundedIo;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            // Retries a failed accept itself, as `axum::serve` does.
            let (stream, peer) = Listener::accept(&mut self.listener).await;
            let slots = (
                self.connections.clone().try_acquire_owned(),
                self.unadmitted.clone().try_acquire_owned(),
            );
            let (Ok(slot), Ok(unadmitted_slot)) = slots else {
                tracing::debug!(%peer, "every connection slot is held; closing");
                continue;
            };
            let state = ConnectionState::new(&self.limits, Instant::now(), Some(unadmitted_slot));
            let connection = Arc::new(Connection {
                peer,
                limits: self.limits,
                state: Mutex::new(state),
                socket_task: AtomicWaker::new(),
            });
            return (BoundedIo::new(stream, connection, slot), peer);
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// A connection's socket, which fails once the connection's deadline passed.
struct BoundedIo {
    connection: Arc<Connection>,
    timer: Pin<Box<Sleep>>,
    // Fields drop in order: the slot is free before the peer sees the close.
    _slot: OwnedSemaphorePermit,
    stream: TcpStream,
}

impl BoundedIo {
    fn new(stream: TcpStream, connection: Arc<Connection>, slot: OwnedSemaphorePermit) -> Self {
        let first_deadline = connection.lock().deadline.unwrap_or_else(Instant::now);
        Self {
            connection,
            timer: Box::pin(tokio::time::sleep_until(first_deadline)),
            _slot: slot,
            stream,
        }
    }

    /// Fails once the deadline has passed; otherwise has the task woken when
    /// it passes or changes.
    fn check_deadline(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        // Registered before the deadline is read, so no change is missed.
        self.connection.socket_task.register(cx.waker());
        let deadline = self.connection.lock().deadline;
        let Some(deadline) = deadline else {
            return Ok(());
        };
        if self.timer.deadline() != deadline {
            self.timer.as_mut().reset(deadline);
        }
        match self.timer.as_mut().poll(cx) {
            Poll::Pending => Ok(()),
            Poll::Ready(()) => {
                tracing::debug!(peer = %self.connection.peer, "connection deadline passed; closing");
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the connection's deadline passed",
                ))
            }
        }
    }
}

impl Drop for BoundedIo {
    fn drop(&mut self) {
        // A request still running may hold the connection's state for longer
        // than the socket lives.
        self.connection.lock().unadmitted_slot = None;
    }
}

impl AsyncRead for BoundedIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check_deadline(cx)?;
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for BoundedIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check_deadline(cx)?;
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.check_deadline(cx)?;
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Free before the peer sees the close, so it can connect again.
        self.connection.lock().unadmitted_slot = None;
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: ForwardingLimits = ForwardingLimits {
        request_head_timeout: Duration::from_secs(1),
        unadmitted_timeout: Duration::from_secs(2),
        request_read_timeout: Duration::from_secs(4),
        idle_timeout: Duration::from_secs(8),
        max_unadmitted_connections: 1,
        max_connections: 1,
    };

    fn at(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    /// Without an admitted request, a connection's deadline moves once, with
    /// its first request; further ones do not extend it.
    #[test]
    fn requests_do_not_prolong_a_connection_that_is_not_admitted() {
        let start = Instant::now();
        let mut state = ConnectionState::new(&LIMITS, start, None);
        assert_eq!(state.deadline, Some(at(start, 1)));
        state.begin_request(&LIMITS, start);
        let only = Some(at(start, 2));
        assert_eq!(state.deadline, only);
        state.begin_request(&LIMITS, at(start, 1));
        assert_eq!(state.deadline, only, "a further request");
    }

    /// A connection has no deadline while an admitted request is open, and
    /// the idle time from when its last one ended; the requests that are not
    /// admitted do not move it.
    #[test]
    fn an_admitted_connection_is_limited_only_while_idle() {
        let start = Instant::now();
        let mut state = ConnectionState::new(&LIMITS, start, None);
        state.begin_request(&LIMITS, start);
        state.admit_request();
        assert_eq!(state.deadline, None);
        state.admit_request();
        state.end_admitted_request(&LIMITS, at(start, 100));
        assert_eq!(state.deadline, None, "one request is still open");
        state.end_admitted_request(&LIMITS, at(start, 200));
        assert_eq!(state.deadline, Some(at(start, 208)));
        state.begin_request(&LIMITS, at(start, 205));
        assert_eq!(state.deadline, Some(at(start, 208)), "not admitted");
        state.admit_request();
        assert_eq!(state.deadline, None, "used again");
    }

    /// The end of the request that upgraded a connection leaves the
    /// WebSocket without a deadline.
    #[test]
    fn an_upgraded_connection_has_no_deadline() {
        let start = Instant::now();
        let mut state = ConnectionState::new(&LIMITS, start, None);
        state.begin_request(&LIMITS, start);
        state.admit_request();
        state.upgraded = true;
        state.end_admitted_request(&LIMITS, start);
        assert_eq!(state.deadline, None);
    }

    /// Admission gives the slot of a connection not admitted yet back.
    #[test]
    fn admission_frees_the_slot() {
        let slots = Arc::new(Semaphore::new(1));
        let slot = slots.clone().try_acquire_owned().expect("a free slot");
        let mut state = ConnectionState::new(&LIMITS, Instant::now(), Some(slot));
        assert_eq!(slots.available_permits(), 0);
        state.begin_request(&LIMITS, Instant::now());
        assert_eq!(slots.available_permits(), 0, "a request alone does not");
        state.admit_request();
        assert_eq!(slots.available_permits(), 1);
    }

    /// A closed socket gives its slot back though a request that runs on
    /// still knows the connection.
    #[tokio::test]
    async fn a_closed_socket_frees_its_slot_while_a_request_runs_on() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let mut bounded = BoundedListener::new(listener, LIMITS);
        let _client = TcpStream::connect(addr).await.expect("connect");
        let (socket, _) = bounded.accept().await;
        let running = OpenRequest::begin(socket.connection.clone());
        assert_eq!(bounded.unadmitted.available_permits(), 0, "held");
        drop(socket);
        assert_eq!(bounded.unadmitted.available_permits(), 1, "free again");
        assert_eq!(bounded.connections.available_permits(), 1);
        drop(running);
    }

    /// Too few descriptors lower the slots, with the reserve kept and at most
    /// half of them for connections not admitted yet; enough leave them.
    #[test]
    fn the_slots_fit_the_descriptors() {
        let own = ForwardingLimits::default();
        assert_eq!(own.needed_descriptors(), 2 * 4096 + 128);
        assert_eq!(own.fitted_to(own.needed_descriptors()), own);
        assert_eq!(own.fitted_to(u64::MAX), own);
        for (descriptors, connections, unadmitted) in [
            (own.needed_descriptors() - 1, 4095, 256),
            (1024, 448, 224),
            (256, 64, 32),
            (100, 2, 1),
            (0, 2, 1),
        ] {
            let fitted = own.fitted_to(descriptors);
            assert_eq!(
                (fitted.max_connections, fitted.max_unadmitted_connections),
                (connections, unadmitted),
                "{descriptors} descriptors"
            );
            assert_eq!(fitted.idle_timeout, own.idle_timeout);
        }
    }

    /// The soft descriptor limit is raised to what the slots need. The test
    /// changes its process's limit, so it runs in a process of its own.
    #[cfg(unix)]
    #[test]
    fn the_soft_descriptor_limit_is_raised_for_the_slots() {
        use crate::remote::fd_limit;
        if !crate::remote::test_process::isolated(
            module_path!(),
            "the_soft_descriptor_limit_is_raised_for_the_slots",
        ) {
            return;
        }
        let wanted = ForwardingLimits {
            max_connections: 200,
            ..ForwardingLimits::default()
        };
        let start = fd_limit::current().expect("limit");
        assert!(start.hard >= wanted.needed_descriptors(), "{start:?}");
        fd_limit::set(fd_limit::NofileLimit {
            soft: 256,
            hard: start.hard,
        })
        .expect("lower");
        assert_eq!(wanted.within_descriptor_limit(), wanted);
        let raised = fd_limit::current().expect("limit");
        assert_eq!((raised.soft, raised.hard), (2 * 200 + 128, start.hard));
    }

    /// The command's bounds are those of the `serve-remote` listener where
    /// both have them.
    #[test]
    fn the_defaults_are_the_remote_listeners() {
        let (own, remote) = (ForwardingLimits::default(), ListenerLimits::default());
        assert_eq!(own.request_head_timeout, remote.request_head_timeout);
        assert_eq!(own.request_read_timeout, remote.request_read_timeout);
        assert_eq!(
            own.max_unadmitted_connections,
            remote.max_pre_auth_connections
        );
        assert_eq!(own.max_connections, remote.max_open_requests);
    }
}
