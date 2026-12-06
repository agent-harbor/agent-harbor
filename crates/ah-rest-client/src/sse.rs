// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server-Sent Events (SSE) streaming support

use ah_rest_api_contract::SessionEvent;
use eventsource_client::{Client, ClientBuilder, SSE};
use futures::StreamExt;
use futures::stream::Stream;
use hyper::client::HttpConnector;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::task::{Context, Poll};
use tokio::sync::mpsc;

use crate::auth::AuthConfig;
use crate::client::RestClient;
use crate::error::{RestClientError, RestClientResult};

/// SSE event stream for session events
pub struct SessionEventStream {
    receiver: mpsc::Receiver<Result<IdentifiedSessionEvent, RestClientError>>,
    _handle: tokio::task::JoinHandle<()>,
    state: Arc<Mutex<StreamState>>,
}

/// The server's refusal of a stream: the status it answered the request
/// with, not `2xx`, and its `Retry-After`
/// ([`SessionEventStream::refusal`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamRefusal {
    /// The HTTP status.
    pub status: u16,
    /// The `Retry-After`, read with [`crate::herd::parse_retry_after`].
    pub retry_after: Option<std::time::Duration>,
}

/// What the stream's task learned of its connections, for the owner's
/// pacing ([`crate::herd::StreamPacer`]): whether the server accepted one,
/// and how it refused the last one it refused.
#[derive(Debug, Default)]
struct StreamState {
    connected: bool,
    refusal: Option<StreamRefusal>,
}

/// A session event with the SSE id the server sent it under, if any.
///
/// The id is the server's resume cursor (`"seq"` or `"seq.sub"` on the hub's
/// topic stream, a position on its legacy one) and is opaque here: a caller
/// hands it back as `from=` ([`SessionEventStream::connect_resuming`]) and
/// compares it only for equality. Usage records the hub serves from its
/// remote-proxy usage table carry none.
#[derive(Clone, Debug, PartialEq)]
pub struct IdentifiedSessionEvent {
    /// The frame's SSE `id:` field; `None` when the server sent none.
    pub id: Option<String>,
    /// The decoded event.
    pub event: SessionEvent,
}

/// [`SessionEventStream`] with each event's SSE id
/// ([`SessionEventStream::identified`]).
pub struct IdentifiedSessionEventStream(SessionEventStream);

impl IdentifiedSessionEventStream {
    /// [`SessionEventStream::connected`].
    pub fn connected(&self) -> bool {
        self.0.connected()
    }

    /// [`SessionEventStream::refusal`].
    pub fn refusal(&self) -> Option<StreamRefusal> {
        self.0.refusal()
    }
}

impl Stream for IdentifiedSessionEventStream {
    type Item = Result<IdentifiedSessionEvent, RestClientError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.receiver.poll_recv(cx)
    }
}

/// How one SSE connection ended, as far as the stream's owner cares.
enum ConnectionEnd {
    /// The server refused the request's credential (`401`) before any event
    /// was delivered. Carries the error the stream reports when the refusal
    /// stands. Nothing was forwarded for this connection, so the owner may
    /// renew the credential and connect again without losing or repeating an
    /// event.
    Unauthorized(String),
    /// The stream ended (its consumer went away, or an error was already
    /// forwarded to it). Nothing more to do.
    Finished,
    /// A following stream's connection ended at the server's clean end of
    /// stream (`eof`), unforwarded, so the owner can resume it
    /// ([`SessionEventStream::follow`]).
    Ended,
}

/// What a following stream ([`SessionEventStream::follow`]) knows of the
/// events it passed, to resume after them.
#[derive(Debug, Default)]
struct Follow {
    /// The SSE id to resume after (`Last-Event-ID`): the last event's id,
    /// or the id a `lagged` frame named as the resume point.
    resume_after: Option<String>,
    /// The connection's last frame was `lagged`: the server ended the follow
    /// and named where to resume (`after: null` names the start).
    lagged: bool,
    /// Session events this connection delivered.
    delivered: usize,
    /// A terminal status was delivered: the session's stream is over.
    terminal: bool,
}

/// The `lagged` SSE event the hub sends when a follower fell behind or the
/// session's topic stopped serving followers (specs/REST-Service/API.md).
const LAGGED_SSE_EVENT: &str = "lagged";

/// A following stream's pause before it resumes: this, doubled for each
/// clean end in a row that delivered nothing and carried no `lagged` frame,
/// up to [`FOLLOW_RESUME_MAX`]. (Short in this crate's tests.)
const FOLLOW_RESUME_BASE: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(5)
} else {
    std::time::Duration::from_millis(250)
};

/// The longest pause between a following stream's resumes: a running
/// session that the hub keeps ending empty-handed (a quiet agent while the
/// session's topic serves followers from history) is asked again this often.
const FOLLOW_RESUME_MAX: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(160)
} else {
    std::time::Duration::from_secs(8)
};

/// Clean ends in a row with nothing new after which a following stream
/// resumes only every [`FOLLOW_RESUME_IDLE`].
const FOLLOW_IDLE_AFTER: u32 = 5;

/// The pause between a following stream's resumes once the server has ended
/// it [`FOLLOW_IDLE_AFTER`] times in a row with nothing new. Each resume
/// costs the hub a read of the session's whole history (its legacy stream
/// loads it before skipping to the cursor), so a session that stays quiet
/// is asked rarely: a long-idle session, or one whose host died while the
/// hub still shows it running.
const FOLLOW_RESUME_IDLE: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(200)
} else {
    std::time::Duration::from_secs(60)
};

/// The pause before a following stream's resume after `empty_ends` clean
/// ends in a row with nothing new.
fn follow_resume_pause(empty_ends: u32) -> std::time::Duration {
    if empty_ends > FOLLOW_IDLE_AFTER {
        return FOLLOW_RESUME_IDLE;
    }
    FOLLOW_RESUME_BASE.saturating_mul(1u32 << empty_ends).min(FOLLOW_RESUME_MAX)
}

impl SessionEventStream {
    /// Create a new SSE stream for session events, authenticated with
    /// `client`'s credential ([`Self::connect_after`]).
    pub async fn connect(client: &RestClient, session_id: &str) -> RestClientResult<Self> {
        Self::connect_after(client, session_id, None).await
    }

    /// Create a new SSE stream for session events after an optional
    /// server-side event cursor, authenticated with `client`'s credential.
    ///
    /// The credential is renewed the way `client`'s other requests renew it
    /// ([`RestClient::with_credential_renewal`], Self-Hosted-Fleet.md §3.5): a
    /// credential known to be expired is renewed before the request, and a
    /// `401` answer renews it once and connects again with the renewed
    /// credential. The refusal arrives before the server sends any event, so
    /// the second connection resumes from the same `after` cursor. A second
    /// `401` is the server's answer and ends the stream with it; a refused
    /// renewal ends it with the renewal's own message
    /// ([`RestClientError::Auth`]). The stream does not reconnect on its own
    /// after other errors; a caller that reconnects calls this again, so its
    /// reconnect is renewed the same way.
    pub async fn connect_after(
        client: &RestClient,
        session_id: &str,
        after: Option<usize>,
    ) -> RestClientResult<Self> {
        let path = match after {
            Some(after) => format!("/api/v1/sessions/{}/events?after={}", session_id, after),
            None => format!("/api/v1/sessions/{}/events", session_id),
        };
        let url = client.base_url().join(&path).map_err(RestClientError::from)?;
        Self::connect_url(client, url, false).await
    }

    /// [`Self::connect_after`] for a follower that must not lose the session's
    /// events when the server ends its stream: the CLI's live views
    /// (`ah agent status --follow`, `ah session view`, the ACP bridge, the
    /// TUI over REST).
    ///
    /// When the server ends a connection cleanly (`eof`), the stream connects
    /// again with `Last-Event-ID` set to the last event's id, or to the id a
    /// `lagged` frame named as its resume point (a hub whose session topic
    /// stopped serving followers ends the stream that way). A `lagged` frame
    /// with no id (`{"after": null}`: nothing passed yet) resumes from the
    /// caller's `after`. The hub resumes after that id, so the events
    /// continue with none lost and none repeated.
    ///
    /// It stops, closing the stream, only after a terminal status (the
    /// session is over). While the session runs it keeps resuming, however
    /// often the server ends empty-handed (until the hub's fix, a session
    /// whose topic serves followers from history may end each quiet stream),
    /// pausing [`follow_resume_pause`] between resumes, at most
    /// [`FOLLOW_RESUME_MAX`]. Refusals (a `404`, a refused credential) and
    /// other errors end it as they end [`Self::connect_after`].
    pub async fn follow(
        client: &RestClient,
        session_id: &str,
        after: Option<usize>,
    ) -> RestClientResult<Self> {
        let path = match after {
            Some(after) => format!("/api/v1/sessions/{}/events?after={}", session_id, after),
            None => format!("/api/v1/sessions/{}/events", session_id),
        };
        let url = client.base_url().join(&path).map_err(RestClientError::from)?;
        Self::connect_url(client, url, true).await
    }

    /// A session-event stream that resumes after the event whose SSE id is
    /// `from` (an id an earlier stream delivered,
    /// [`IdentifiedSessionEvent::id`]) and keeps only the event types named
    /// in `kinds` (the wire type names, `llm_usage` for usage records), with
    /// `client`'s credential renewed as in [`Self::connect_after`].
    ///
    /// Both are requests: a hub that predates `?from=`/`?kinds=` (HHP-M4)
    /// ignores them and replays the session from its first event, all kinds.
    /// A caller that must not see an event twice de-duplicates on the ids.
    pub async fn connect_resuming(
        client: &RestClient,
        session_id: &str,
        from: Option<&str>,
        kinds: &[&str],
    ) -> RestClientResult<Self> {
        let mut url = client
            .base_url()
            .join(&format!("/api/v1/sessions/{session_id}/events"))
            .map_err(RestClientError::from)?;
        if from.is_some() || !kinds.is_empty() {
            let mut query = url.query_pairs_mut();
            if let Some(from) = from {
                query.append_pair("from", from);
            }
            if !kinds.is_empty() {
                query.append_pair("kinds", &kinds.join(","));
            }
        }
        Self::connect_url(client, url, false).await
    }

    /// The events with their SSE ids.
    pub fn identified(self) -> IdentifiedSessionEventStream {
        IdentifiedSessionEventStream(self)
    }

    /// [`Self::connect_after`]'s connection, renewal and forwarding, for `url`;
    /// with `follow`, also [`Self::follow`]'s resumes.
    async fn connect_url(
        client: &RestClient,
        url: url::Url,
        follow: bool,
    ) -> RestClientResult<Self> {
        // The first connection is prepared here, so a credential known to be
        // expired that cannot be renewed, or one that cannot be rendered as a
        // header, fails this call rather than the stream's first item.
        client.ensure_fresh_credential().await?;
        let auth = client.effective_auth();
        let first = authenticated_source(&url, &auth, None)?;

        let client = client.clone();
        let (tx, rx) = mpsc::channel(32);
        let state = Arc::new(Mutex::new(StreamState::default()));
        let task_state = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            let mut source = first;
            let mut presented = auth.method;
            let mut renewed = false;
            let mut tracker = follow.then(Follow::default);
            let mut empty_ends = 0u32;
            loop {
                let end = forward_events(source, &tx, &task_state, tracker.as_mut()).await;
                let message = match end {
                    ConnectionEnd::Finished => return,
                    ConnectionEnd::Unauthorized(message) => message,
                    ConnectionEnd::Ended => {
                        let Some(follow) = tracker.as_mut() else {
                            return;
                        };
                        if follow.terminal {
                            return;
                        }
                        if follow.lagged || follow.delivered > 0 {
                            empty_ends = 0;
                        } else {
                            empty_ends = empty_ends.saturating_add(1);
                        }
                        // A pause before each resume, longer while the
                        // server keeps ending empty-handed.
                        tokio::time::sleep(follow_resume_pause(empty_ends)).await;
                        if tx.is_closed() {
                            return;
                        }
                        follow.lagged = false;
                        follow.delivered = 0;
                        let resume = follow.resume_after.clone();
                        let next = match client.ensure_fresh_credential().await {
                            Ok(()) => {
                                let auth = client.effective_auth();
                                let next = authenticated_source(
                                    &resume_url(&url, resume.as_deref()),
                                    &auth,
                                    resume,
                                );
                                presented = auth.method;
                                next
                            }
                            Err(err) => Err(err),
                        };
                        match next {
                            Ok(next) => {
                                source = next;
                                continue;
                            }
                            Err(err) => {
                                let _ = tx.send(Err(err)).await;
                                return;
                            }
                        }
                    }
                };
                // Renew once per stream, naming the credential the refused
                // request actually carried, so a renewal shared by concurrent
                // requests can tell that another one already replaced it.
                let outcome = if renewed {
                    Ok(false)
                } else {
                    client.renew_after_rejecting(&presented).await
                };
                let failure = match outcome {
                    Ok(true) => {
                        renewed = true;
                        let auth = client.effective_auth();
                        // A follower refused on a resume resumes from the
                        // same point once renewed.
                        let resume = tracker.as_ref().and_then(|f| f.resume_after.clone());
                        match authenticated_source(
                            &resume_url(&url, resume.as_deref()),
                            &auth,
                            resume,
                        ) {
                            Ok(next) => {
                                source = next;
                                presented = auth.method;
                                continue;
                            }
                            Err(err) => err,
                        }
                    }
                    // No renewal configured, or the renewed credential was
                    // refused too: the server's answer stands.
                    Ok(false) => RestClientError::Sse(message),
                    Err(err) => err,
                };
                let _ = tx.send(Err(failure)).await;
                return;
            }
        });

        Ok(SessionEventStream {
            receiver: rx,
            _handle: handle,
            state,
        })
    }

    /// Whether the server accepted a connection of this stream (answered
    /// it `2xx`), so its end is a disconnect rather than a refusal.
    pub fn connected(&self) -> bool {
        lock_state(&self.state).connected
    }

    /// How the server refused this stream's last refused connection, when
    /// it refused one.
    pub fn refusal(&self) -> Option<StreamRefusal> {
        lock_state(&self.state).refusal
    }

    /// Create a new SSE stream for a **shared permalink** — the stable
    /// `<base>/s/<session_id>?st=<token>[&after=N]` route (Session-Sharing M6).
    ///
    /// Unlike [`Self::connect_after`], this attaches **no** credential and
    /// renews nothing: the `st` capability token is the sole authorization for
    /// a permalink, so no bearer/tenant headers are attached. The event-decode
    /// path is identical (`event_type == "session"`).
    pub async fn connect_permalink(
        base_url: &url::Url,
        session_id: &str,
        token: &str,
        after: Option<usize>,
    ) -> RestClientResult<Self> {
        let mut url =
            base_url.join(&format!("/s/{}", session_id)).map_err(RestClientError::from)?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("st", token);
            if let Some(after) = after {
                qp.append_pair("after", &after.to_string());
            }
        }

        if let Some(refusal) = crate::test_isolation::off_host_refusal(url.as_str()) {
            return Err(RestClientError::RefusedUnderTest(refusal));
        }
        let builder = ClientBuilder::for_url(url.as_str())
            .map_err(|e| RestClientError::Sse(e.to_string()))?;

        // No `auth.headers()`: the `st` token in the query is the authorization.
        let source = builder.build_with_conn(session_event_connector(base_url.as_str()));
        let (tx, rx) = mpsc::channel(32);
        let state = Arc::new(Mutex::new(StreamState::default()));
        let task_state = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            if let ConnectionEnd::Unauthorized(message) =
                forward_events(source, &tx, &task_state, None).await
            {
                let _ = tx.send(Err(RestClientError::Sse(message))).await;
            }
        });

        Ok(SessionEventStream {
            receiver: rx,
            _handle: handle,
            state,
        })
    }
}

/// An eventsource client for `url` that presents `auth`'s headers; the
/// generic session-event route authenticates via headers. `last_event_id`
/// is sent as `Last-Event-ID` (a following stream's resume).
fn authenticated_source(
    url: &url::Url,
    auth: &AuthConfig,
    last_event_id: Option<String>,
) -> RestClientResult<impl Client> {
    // The event stream connects outside `RestClient`'s send path, so it asks
    // the same test-run check (Self-Hosted-Fleet.md §"Under a test run").
    if let Some(refusal) = crate::test_isolation::off_host_refusal(url.as_str()) {
        return Err(RestClientError::RefusedUnderTest(refusal));
    }
    let mut builder =
        ClientBuilder::for_url(url.as_str()).map_err(|e| RestClientError::Sse(e.to_string()))?;
    if let Some(id) = last_event_id {
        builder = builder.last_event_id(id);
    }
    let headers = auth.headers().map_err(|e| RestClientError::Auth(e.to_string()))?;
    for (name, value) in headers.iter() {
        if let Ok(val) = value.to_str() {
            builder = builder
                .header(name.as_str(), val)
                .map_err(|e| RestClientError::Sse(e.to_string()))?;
        }
    }
    Ok(builder.build_with_conn(session_event_connector(url.as_str())))
}

/// How many times this process loaded the platform's root certificates for
/// session-event streams ([`native_root_store`]). Read by the tests that
/// guard the once-per-process load.
static NATIVE_ROOT_LOADS: AtomicUsize = AtomicUsize::new(0);

/// The platform's trusted root certificates, as a rustls root store.
///
/// Loading them is expensive: on macOS each call asks `trustd` for the trust
/// settings of every certificate in the keychains, over XPC
/// (`SecTrustSettingsCopyTrustSettings`), which costs tens to hundreds of
/// milliseconds of CPU. Call it once per process ([`session_event_connector`]).
///
/// A store that cannot be read, or holds no usable certificate, is logged and
/// left empty: an `https` stream then fails its TLS handshake with that cause,
/// while a plain `http` stream (a local server) still connects. The
/// eventsource client's own `build` panics instead.
fn native_root_store() -> rustls_021::RootCertStore {
    NATIVE_ROOT_LOADS.fetch_add(1, Ordering::Relaxed);
    let mut roots = rustls_021::RootCertStore::empty();
    match rustls_native_certs_06::load_native_certs() {
        Ok(certs) => {
            let (added, ignored) = roots.add_parsable_certificates(
                &certs.into_iter().map(|cert| cert.0).collect::<Vec<_>>(),
            );
            tracing::debug!(added, ignored, "loaded the platform's root certificates");
        }
        Err(error) => {
            tracing::warn!(%error, "could not load the platform's root certificates");
        }
    }
    if roots.is_empty() {
        tracing::warn!("no usable platform root certificate: https session streams will fail");
    }
    roots
}

/// The platform's roots, loaded once per process (see [`native_root_store`]).
static NATIVE_ROOTS: LazyLock<rustls_021::RootCertStore> = LazyLock::new(native_root_store);

/// The HTTPS-or-HTTP connector over `roots`, with HTTP/1.1 and HTTP/2: what
/// `eventsource_client::ClientBuilder::build` builds.
fn connector_over(roots: rustls_021::RootCertStore) -> HttpsConnector<HttpConnector> {
    let tls = rustls_021::ClientConfig::builder()
        .with_safe_defaults()
        .with_root_certificates(roots)
        .with_no_client_auth();
    HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_or_http()
        .enable_http1()
        .enable_http2()
        .build()
}

/// The process's one session-event connector (platform roots only).
static SESSION_EVENT_CONNECTOR: LazyLock<HttpsConnector<HttpConnector>> =
    LazyLock::new(|| connector_over(NATIVE_ROOTS.clone()));

/// The connector for one session-event stream connection to `url`. Public so
/// every eventsource client of a configured server (the tray's fleet feed, the
/// vault sync invalidation stream) connects through it with
/// `eventsource_client::ClientBuilder::build_with_conn`.
///
/// A server with no registered CA ([`crate::trust::anchor_ders`]) gets a clone
/// of the process's one connector, which shares its TLS configuration and so
/// its root store (an `Arc`). Each connection still gets its own HTTP client
/// and TCP connection. `eventsource_client::ClientBuilder::build` would build a
/// new connector, and load the roots again, on every call, which a stream
/// reconnecting to a hub that refuses it made a loop of `trustd` calls
/// (LRC-AREQ1, the usage feed's reconnects). A server whose catalog entry names
/// a `ca_cert_file` gets a connector over the platform roots (already loaded)
/// plus that CA, for that stream only.
pub fn session_event_connector(url: &str) -> HttpsConnector<HttpConnector> {
    let anchors = crate::trust::anchor_ders(url);
    if anchors.is_empty() {
        return SESSION_EVENT_CONNECTOR.clone();
    }
    let mut roots = NATIVE_ROOTS.clone();
    for der in anchors {
        if let Err(error) = roots.add(&rustls_021::Certificate(der)) {
            tracing::warn!(%error, "ignoring a registered server CA the stream cannot use");
        }
    }
    connector_over(roots)
}

/// The URL a following stream resumes on: `url` when there is no id to
/// resume after (the caller's own cursor), else `url` without its cursor
/// queries, since the server prefers a query cursor (`from`, `after`) over
/// `Last-Event-ID`. Other queries (`kinds`) are kept.
fn resume_url(url: &url::Url, resume_after: Option<&str>) -> url::Url {
    if resume_after.is_none() {
        return url.clone();
    }
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| name != "after" && name != "from")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let mut resumed = url.clone();
    resumed.set_query(None);
    if !kept.is_empty() {
        resumed.query_pairs_mut().extend_pairs(kept);
    }
    resumed
}

/// Decode `session` SSE frames from one eventsource connection into `tx`
/// until the connection or its consumer ends.
///
/// With `follow` (a following stream), the server's clean end (`eof`) is
/// not forwarded but handed back ([`ConnectionEnd::Ended`]), and `follow`
/// records where to resume: each delivered event's id, and the id a
/// `lagged` frame names.
///
/// A `401` answer is handed back unforwarded
/// ([`ConnectionEnd::Unauthorized`]) so the owner can renew the credential;
/// every other error is forwarded and ends the connection (the eventsource
/// client's own reconnect, which would present the same headers again, is
/// never polled).
async fn forward_events(
    source: impl Client,
    tx: &mpsc::Sender<Result<IdentifiedSessionEvent, RestClientError>>,
    state: &Mutex<StreamState>,
    mut follow: Option<&mut Follow>,
) -> ConnectionEnd {
    let mut stream = source.stream();
    while let Some(event) = stream.next().await {
        if let Err(eventsource_client::Error::UnexpectedResponse(response, _)) = &event {
            let retry_after =
                response.get_header_value("retry-after").ok().flatten().and_then(|value| {
                    crate::herd::parse_retry_after(value, std::time::SystemTime::now())
                });
            lock_state(state).refusal = Some(StreamRefusal {
                status: response.status(),
                retry_after,
            });
        }
        match event {
            Ok(SSE::Connected(_)) => {
                // No payload to decode; the server accepted the connection.
                lock_state(state).connected = true;
            }
            Ok(SSE::Event(ev)) => {
                if ev.event_type == LAGGED_SSE_EVENT {
                    if let Some(follow) = follow.as_deref_mut() {
                        // The resume point the server named, if any; with
                        // none (`after: null`), the last id passed stands.
                        if let Some(id) = ev.id.filter(|id| !id.is_empty()) {
                            follow.resume_after = Some(id);
                        }
                        follow.lagged = true;
                    }
                    continue;
                }
                // Default event type is "message"; server uses "session"
                if ev.event_type != "session" && !ev.event_type.is_empty() {
                    continue;
                }
                match serde_json::from_str::<SessionEvent>(&ev.data) {
                    Ok(parsed) => {
                        let identified = IdentifiedSessionEvent {
                            id: ev.id.filter(|id| !id.is_empty()),
                            event: parsed,
                        };
                        if let Some(follow) = follow.as_deref_mut() {
                            if identified.id.is_some() {
                                follow.resume_after.clone_from(&identified.id);
                            }
                            follow.lagged = false;
                            follow.delivered += 1;
                            if let SessionEvent::Status(status) = &identified.event {
                                follow.terminal = status.status.is_terminal();
                            }
                        }
                        if tx.send(Ok(identified)).await.is_err() {
                            return ConnectionEnd::Finished;
                        }
                    }
                    Err(err) => {
                        let _ = tx.send(Err(RestClientError::Sse(err.to_string()))).await;
                        return ConnectionEnd::Finished;
                    }
                }
            }
            Ok(SSE::Comment(_)) => {}
            // The refusal is the answer to the request itself, so no event of
            // this connection has been forwarded yet.
            Err(eventsource_client::Error::UnexpectedResponse(response, _))
                if response.status() == 401 =>
            {
                return ConnectionEnd::Unauthorized(format!(
                    "unexpected response: {}",
                    response.status()
                ));
            }
            // The server ended the stream cleanly: a follower resumes.
            Err(eventsource_client::Error::Eof) if follow.is_some() => {
                return ConnectionEnd::Ended;
            }
            Err(err) => {
                let _ = tx.send(Err(RestClientError::Sse(err.to_string()))).await;
                return ConnectionEnd::Finished;
            }
        }
    }
    ConnectionEnd::Finished
}

/// The stream's state, also when a holder panicked: it is two plain facts.
fn lock_state(state: &Mutex<StreamState>) -> std::sync::MutexGuard<'_, StreamState> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Stream for SessionEventStream {
    type Item = Result<SessionEvent, RestClientError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver
            .poll_recv(cx)
            .map(|item| item.map(|item| item.map(|identified| identified.event)))
    }
}

#[cfg(test)]
mod tests {
    //! The once-per-process root load is tested against a real local HTTP
    //! server (axum) that refuses the stream, with the real eventsource
    //! client and the real connector; nothing is mocked. The loads are
    //! counted by [`super::NATIVE_ROOT_LOADS`], incremented by the function
    //! that loads the roots.

    use super::*;
    use crate::auth::AuthConfig;
    use crate::client::RestClient;
    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::get;
    use std::sync::Arc;

    /// A local server answering every session-event stream, generic or
    /// shared permalink, with `404`; the number of requests it answered.
    async fn refusing_server() -> (String, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let (generic, permalink) = (hits.clone(), hits.clone());
        let app = Router::new()
            .route(
                "/api/v1/sessions/:id/events",
                get(move || {
                    generic.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::NOT_FOUND }
                }),
            )
            .route(
                "/s/:id",
                get(move || {
                    permalink.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::NOT_FOUND }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        (format!("http://{addr}"), hits)
    }

    /// The first item of `stream`, which a refusing server makes an error.
    async fn refusal(mut stream: SessionEventStream) -> RestClientError {
        let item = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next())
            .await
            .expect("an answer within the timeout")
            .expect("the stream yields an item");
        item.expect_err("the server refused the stream")
    }

    /// Asserts, after `attempts` refused connections all reached the server
    /// (`hits`), that this process loaded the platform's roots exactly once.
    /// nextest runs each test in its own process, so each test below starts
    /// from no load: a path that built its own connector (or called
    /// `ClientBuilder::build`, which loads uncounted roots) fails the test of
    /// that path alone.
    fn assert_one_root_load(hits: &AtomicUsize, attempts: usize) {
        // Vacuity guard: every attempt reached the server, so each one
        // connected through a connector.
        assert_eq!(
            hits.load(Ordering::SeqCst),
            attempts,
            "every attempt connected"
        );
        assert_eq!(
            NATIVE_ROOT_LOADS.load(Ordering::SeqCst),
            1,
            "the roots are loaded once per process, not once per connection"
        );
    }

    /// How many refused connections each test makes.
    const ATTEMPTS: usize = 6;

    /// LRC-AREQ1 (the usage feed's reconnects): a session-event stream that
    /// is refused again and again, as the hub refuses a session it does not
    /// serve, loads the platform's root certificates once per process, not
    /// once per connection. On macOS each load is an XPC round trip to
    /// `trustd` per keychain certificate; loaded per attempt it kept recorder
    /// wrappers at 12-31% CPU each.
    #[tokio::test]
    async fn a_stream_refused_many_times_loads_the_native_roots_once() {
        let (url, hits) = refusing_server().await;
        let client = RestClient::from_url(&url, AuthConfig::default()).expect("client");
        for _ in 0..ATTEMPTS {
            let stream = client.stream_session_events("s-1").await.expect("connect");
            let error = refusal(stream).await;
            assert!(
                matches!(&error, RestClientError::Sse(message) if message.contains("404")),
                "{error:?}"
            );
        }
        assert_one_root_load(&hits, ATTEMPTS);
    }

    /// The same for the shared-permalink stream, which builds its eventsource
    /// client on its own path ([`SessionEventStream::connect_permalink`]).
    #[tokio::test]
    async fn a_permalink_stream_refused_many_times_loads_the_native_roots_once() {
        let (url, hits) = refusing_server().await;
        let base = url::Url::parse(&url).expect("url");
        for _ in 0..ATTEMPTS {
            let stream = SessionEventStream::connect_permalink(&base, "s-1", "token", None)
                .await
                .expect("connect");
            let error = refusal(stream).await;
            assert!(
                matches!(&error, RestClientError::Sse(message) if message.contains("404")),
                "{error:?}"
            );
        }
        assert_one_root_load(&hits, ATTEMPTS);
    }

    /// One connection of [`scripted_server`]: how many events after the
    /// request's cursor it sends, then whether it ends with a `lagged` frame
    /// (and the id that frame names, if any).
    #[derive(Clone, Copy)]
    struct Connection {
        events: usize,
        lagged: Option<Option<u64>>,
    }

    /// The cursor each request carried: its `after`/`from` query and its
    /// `Last-Event-ID` header.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct Request {
        query_cursor: Option<String>,
        last_event_id: Option<String>,
    }

    /// The session's events, ids 1.. : running, running, completed.
    fn session_event_json(id: u64) -> String {
        let status = if id == 3 { "completed" } else { "running" };
        format!(r#"{{"type":"status","status":"{status}","timestamp":{id}}}"#)
    }

    /// A local server holding a session of three events (ids 1, 2, 3) that
    /// resumes each request after its cursor, as the hub does (a query
    /// cursor wins over `Last-Event-ID`), and ends its connections as
    /// `script` says (the last entry repeats). A client that resumes from
    /// the wrong place gets events again, or misses them.
    async fn scripted_server(
        script: Vec<Connection>,
    ) -> (String, Arc<std::sync::Mutex<Vec<Request>>>) {
        let requests = Arc::new(std::sync::Mutex::new(Vec::<Request>::new()));
        let seen = requests.clone();
        let app = Router::new().route(
            "/api/v1/sessions/:id/events",
            get(
                move |axum::extract::Query(query): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                >,
                      headers: axum::http::HeaderMap| {
                    let request = Request {
                        query_cursor: query.get("from").or(query.get("after")).cloned(),
                        last_event_id: headers
                            .get("last-event-id")
                            .and_then(|value| value.to_str().ok())
                            .map(str::to_string),
                    };
                    let index = {
                        let mut seen = seen.lock().unwrap();
                        seen.push(request.clone());
                        seen.len() - 1
                    };
                    let plan = script[index.min(script.len() - 1)];
                    async move {
                        let after: u64 = request
                            .query_cursor
                            .or(request.last_event_id)
                            .and_then(|cursor| cursor.parse().ok())
                            .unwrap_or(0);
                        let mut body = String::new();
                        for id in (after + 1..=3).take(plan.events) {
                            body.push_str(&format!(
                                "event: session\nid: {id}\ndata: {}\n\n",
                                session_event_json(id)
                            ));
                        }
                        if let Some(named) = plan.lagged {
                            body.push_str("event: lagged\n");
                            match named {
                                Some(id) => body.push_str(&format!(
                                    "id: {id}\ndata: {{\"after\":\"{id}\"}}\n\n"
                                )),
                                None => body.push_str("data: {\"after\":null}\n\n"),
                            }
                        }
                        (
                            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                            body,
                        )
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        (format!("http://{addr}"), requests)
    }

    /// The timestamps (the session's event ids) a follower of `url`'s session
    /// passes on until its stream closes, the follow starting at `after`.
    async fn followed(url: &str, after: Option<usize>) -> Vec<u64> {
        let client = RestClient::from_url(url, AuthConfig::default()).expect("client");
        let mut stream = SessionEventStream::follow(&client, "s-1", after).await.expect("connect");
        let mut passed = Vec::new();
        loop {
            let item = tokio::time::timeout(std::time::Duration::from_secs(20), stream.next())
                .await
                .expect("the stream ends within the timeout");
            match item {
                Some(Ok(SessionEvent::Status(status))) => passed.push(status.timestamp),
                Some(Ok(other)) => panic!("unexpected event {other:?}"),
                Some(Err(error)) => panic!("the follower ended in an error: {error}"),
                None => return passed,
            }
        }
    }

    /// Issue 2026-12-03 (a REST-created session's live events stream ends in
    /// one lagged frame when its recording is uploaded): the hub ends the
    /// stream with `lagged {"after": null}` before passing any event. The
    /// follower connects again from its own start and passes every event
    /// once, closing after the terminal status.
    #[tokio::test]
    async fn a_follower_resumes_after_a_lagged_end_that_names_no_event() {
        let (url, requests) = scripted_server(vec![
            Connection {
                events: 0,
                lagged: Some(None),
            },
            Connection {
                events: 3,
                lagged: None,
            },
        ])
        .await;
        let passed = followed(&url, None).await;
        assert_eq!(
            passed,
            vec![1, 2, 3],
            "the follower kept the session's events across the server's end: none lost, none repeated"
        );
        assert_eq!(
            *requests.lock().unwrap(),
            vec![Request::default(), Request::default()],
            "it resumed from its own start, nothing having passed"
        );
    }

    /// A clean end mid-session (no `lagged` frame): the follower resumes
    /// with `Last-Event-ID` set to the last event it passed, without its
    /// first cursor (`?after=0`, which the server would prefer).
    #[tokio::test]
    async fn a_follower_resumes_after_a_clean_end_from_its_last_event() {
        let (url, requests) = scripted_server(vec![
            Connection {
                events: 2,
                lagged: None,
            },
            Connection {
                events: 3,
                lagged: None,
            },
        ])
        .await;
        let passed = followed(&url, Some(0)).await;
        assert_eq!(
            passed,
            vec![1, 2, 3],
            "the follower kept the session's events across the server's end: none lost, none repeated"
        );
        let requests = requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "one resume: {requests:?}");
        assert_eq!(
            requests[1],
            Request {
                query_cursor: None,
                last_event_id: Some("2".to_string())
            },
            "it resumed after the last event it passed"
        );
    }

    /// A `lagged` end that names its resume point (the legacy position of
    /// the last event passed): the follower resumes there.
    #[tokio::test]
    async fn a_follower_resumes_where_a_lagged_end_says() {
        let (url, requests) = scripted_server(vec![
            Connection {
                events: 1,
                lagged: Some(Some(1)),
            },
            Connection {
                events: 3,
                lagged: None,
            },
        ])
        .await;
        let passed = followed(&url, None).await;
        assert_eq!(
            passed,
            vec![1, 2, 3],
            "the follower kept the session's events across the server's end: none lost, none repeated"
        );
        assert_eq!(
            requests.lock().unwrap()[1].last_event_id.as_deref(),
            Some("1"),
            "it resumed at the id the lagged frame named"
        );
    }

    /// A running session whose quiet stream the hub ends again and again
    /// with nothing new (until the hub's fix, a session whose topic serves
    /// followers from history): the follower keeps resuming, and gets the
    /// event that comes after six empty ends.
    #[tokio::test]
    async fn a_follower_keeps_resuming_a_running_session_that_ends_empty() {
        let mut script = vec![Connection {
            events: 1,
            lagged: None,
        }];
        script.extend(std::iter::repeat_n(
            Connection {
                events: 0,
                lagged: None,
            },
            6,
        ));
        script.push(Connection {
            events: 3,
            lagged: None,
        });
        let (url, requests) = scripted_server(script).await;
        let passed = followed(&url, None).await;
        assert_eq!(
            passed,
            vec![1, 2, 3],
            "the follower kept the session's events across the server's end: none lost, none repeated"
        );
        let requests = requests.lock().unwrap().clone();
        assert_eq!(
            requests.len(),
            8,
            "the first connection, six empty ones, the last"
        );
        assert!(
            requests[1..]
                .iter()
                .all(|request| request.last_event_id.as_deref() == Some("1")),
            "each resume after the last event passed: {requests:?}"
        );
    }

    /// The pause between resumes doubles while the server keeps ending
    /// empty-handed, up to its cap, and becomes the idle pause once the
    /// session has stayed quiet for [`FOLLOW_IDLE_AFTER`] ends.
    #[test]
    fn the_resume_pause_doubles_up_to_its_cap_then_idles() {
        assert_eq!(follow_resume_pause(0), FOLLOW_RESUME_BASE);
        assert_eq!(follow_resume_pause(1), FOLLOW_RESUME_BASE * 2);
        assert_eq!(follow_resume_pause(FOLLOW_IDLE_AFTER), FOLLOW_RESUME_MAX);
        assert_eq!(
            follow_resume_pause(FOLLOW_IDLE_AFTER + 1),
            FOLLOW_RESUME_IDLE
        );
        assert_eq!(follow_resume_pause(u32::MAX), FOLLOW_RESUME_IDLE);
    }

    /// Verifies that SessionEvent JSON can be correctly deserialized into the Status variant
    /// with proper field extraction.
    #[test]
    fn test_session_event_parsing() {
        let event_json = r#"{
            "type": "status",
            "status": "running",
            "timestamp": 1733030400
        }"#;

        let event: ah_rest_api_contract::SessionEvent = serde_json::from_str(event_json).unwrap();
        match event {
            ah_rest_api_contract::SessionEvent::Status(event) => {
                assert_eq!(event.status, ah_rest_api_contract::SessionStatus::Running);
            }
            _ => panic!("Expected Status event"),
        }
    }

    /// The session-event stream trusts the CA a catalog entry names
    /// (`ca_cert_file`), through the rustls 0.21 connector built from
    /// [`crate::trust::anchor_ders`]. Real TLS: a server behind a throwaway CA
    /// completes a handshake only for a stream opened after the CA is
    /// registered (the canned JSON answer is not an event stream, so the
    /// stream still ends in an error; what is asserted is the TLS handshake).
    #[tokio::test]
    async fn a_stream_to_a_server_with_a_registered_ca_completes_the_handshake() {
        use crate::trust::test_tls::TestTlsServer;
        let server = TestTlsServer::start("{}").await;
        let dir = tempfile::tempdir().unwrap();
        let client = RestClient::from_url(&server.url, AuthConfig::default()).expect("client");

        let stream = client.stream_session_events("s-1").await.expect("connect");
        refusal(stream).await;
        assert_eq!(
            server.handshakes.load(Ordering::SeqCst),
            0,
            "without the CA the handshake is refused"
        );

        server.register_catalog_ca(dir.path(), "hub");
        let stream = client.stream_session_events("s-1").await.expect("connect");
        refusal(stream).await;
        assert_eq!(
            server.handshakes.load(Ordering::SeqCst),
            1,
            "with the CA it completes"
        );
    }
}
