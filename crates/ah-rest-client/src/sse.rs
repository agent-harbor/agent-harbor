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
        Self::connect_url(client, url).await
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
        Self::connect_url(client, url).await
    }

    /// The events with their SSE ids.
    pub fn identified(self) -> IdentifiedSessionEventStream {
        IdentifiedSessionEventStream(self)
    }

    /// [`Self::connect_after`]'s connection, renewal and forwarding, for `url`.
    async fn connect_url(client: &RestClient, url: url::Url) -> RestClientResult<Self> {
        // The first connection is prepared here, so a credential known to be
        // expired that cannot be renewed, or one that cannot be rendered as a
        // header, fails this call rather than the stream's first item.
        client.ensure_fresh_credential().await?;
        let auth = client.effective_auth();
        let first = authenticated_source(&url, &auth)?;

        let client = client.clone();
        let (tx, rx) = mpsc::channel(32);
        let state = Arc::new(Mutex::new(StreamState::default()));
        let task_state = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            let mut source = first;
            let mut presented = auth.method;
            let mut renewed = false;
            loop {
                let message = match forward_events(source, &tx, &task_state).await {
                    ConnectionEnd::Finished => return,
                    ConnectionEnd::Unauthorized(message) => message,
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
                        match authenticated_source(&url, &auth) {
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

        let builder = ClientBuilder::for_url(url.as_str())
            .map_err(|e| RestClientError::Sse(e.to_string()))?;

        // No `auth.headers()`: the `st` token in the query is the authorization.
        let source = builder.build_with_conn(session_event_connector(base_url.as_str()));
        let (tx, rx) = mpsc::channel(32);
        let state = Arc::new(Mutex::new(StreamState::default()));
        let task_state = Arc::clone(&state);
        let handle = tokio::spawn(async move {
            if let ConnectionEnd::Unauthorized(message) =
                forward_events(source, &tx, &task_state).await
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
/// generic session-event route authenticates via headers.
fn authenticated_source(url: &url::Url, auth: &AuthConfig) -> RestClientResult<impl Client> {
    let mut builder =
        ClientBuilder::for_url(url.as_str()).map_err(|e| RestClientError::Sse(e.to_string()))?;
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

/// Decode `session` SSE frames from one eventsource connection into `tx`
/// until the connection or its consumer ends.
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
