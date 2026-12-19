// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Letting the process that hosts the REST server observe its traffic.
//!
//! The per-user daemon idles out only while no REST request is in flight
//! (Auto-Daemonization.md §_Activity and idle shutdown_). A request counts from
//! its arrival until its response body has been sent or dropped, so a
//! long-lived SSE stream counts for as long as it is open. The daemon supplies
//! a [`RequestActivityObserver`] through [`crate::Server::with_request_activity`];
//! this module wraps every response body so the observer's token lives exactly
//! as long as the response does.
//!
//! A WebSocket upgrade is the exception: its response (`101 Switching
//! Protocols`) ends at once while the connection it hands over stays open. So
//! the middleware also puts an [`UpgradeActivity`] into the request's
//! extensions, and every handler that upgrades takes it and holds
//! [`hold_upgraded`]'s token inside its `on_upgrade` task, for as long as the
//! upgraded connection lives.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use hyper::body::{Body as HttpBody, Frame, SizeHint};

/// Held for the life of one request and its response body; dropping it ends
/// that request's activity.
pub type ActivityToken = Box<dyn std::any::Any + Send + Sync>;

/// Told about every REST request the server receives.
pub trait RequestActivityObserver: Send + Sync + 'static {
    /// A request arrived. The returned token is dropped once the response body
    /// has been sent in full or dropped unsent (the client went away).
    fn request_started(&self) -> ActivityToken;
}

/// The activity observer of the request being served, for a handler that
/// turns the request into a long-lived upgraded connection.
///
/// Extract it as `Option<Extension<UpgradeActivity>>`: it is absent when the
/// server has no observer (every server but the per-user daemon).
#[derive(Clone)]
pub struct UpgradeActivity(Arc<dyn RequestActivityObserver>);

impl UpgradeActivity {
    /// Begin the activity of an upgraded connection; hold the token until the
    /// connection ends.
    pub fn hold(&self) -> ActivityToken {
        self.0.request_started()
    }
}

/// [`UpgradeActivity::hold`] for the optional extractor the upgrading handlers
/// take: `None` when the server observes nothing.
pub fn hold_upgraded(activity: Option<axum::Extension<UpgradeActivity>>) -> Option<ActivityToken> {
    activity.map(|axum::Extension(activity)| activity.hold())
}

/// Whether `request` is the Background Process's own feed, poll or fleet popup
/// read, which the daemon does not count as activity (Auto-Daemonization.md
/// §_Activity and idle shutdown_, "Tray traffic", amended 2026-12-07 for the
/// fleet popup's two routes).
///
/// The tag is a plain header any local process can send, so it is honoured only
/// where honouring it hides nothing: a `GET` (never a mutation) of exactly the
/// tray's activity stream, its feedback poll (`channel=tray`), the balance
/// snapshot, the fleet event stream or the offered remedies
/// (`/api/v1/fleet/remedies?status=offered`, FBAL-M4), that is not a
/// WebSocket upgrade, with
/// the exact tag value. Everything else is an ordinary request however it is
/// labelled. The fleet event stream is Server-Sent Events: an ordinary `GET`
/// whose response stays open, with no `Upgrade` header, so the WebSocket
/// exclusion does not apply to it.
pub fn is_tray_traffic(request: &Request) -> bool {
    use ah_rest_api_contract::tray_traffic::{
        TRAY_ACTIVITY_PATH, TRAY_FEEDBACK_PATH, TRAY_FLEET_BALANCE_PATH, TRAY_FLEET_EVENTS_PATH,
        TRAY_FLEET_REMEDIES_PATH,
    };
    let headers = request.headers();
    let tagged = is_tray_tagged(headers);
    if !tagged
        || request.method() != axum::http::Method::GET
        || headers.contains_key(axum::http::header::UPGRADE)
    {
        return false;
    }
    let uri = request.uri();
    match uri.path() {
        TRAY_ACTIVITY_PATH | TRAY_FLEET_BALANCE_PATH | TRAY_FLEET_EVENTS_PATH => true,
        // The offered remedies only: the projection the popup reads.
        TRAY_FLEET_REMEDIES_PATH => uri
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == "status=offered")),
        TRAY_FEEDBACK_PATH => uri
            .query()
            .is_some_and(|query| query.split('&').any(|pair| pair == "channel=tray")),
        _ => false,
    }
}

/// Whether `headers` carry the tray's tag: exactly one
/// [`TRAY_CLIENT_HEADER`](ah_rest_api_contract::tray_traffic::TRAY_CLIENT_HEADER)
/// with exactly the value
/// [`TRAY_CLIENT_VALUE`](ah_rest_api_contract::tray_traffic::TRAY_CLIENT_VALUE).
/// The tag only says who asks; what it is honoured for is
/// [`is_tray_traffic`]'s decision, and the fleet event stream uses it to send
/// the tray the remedies' projection (FBAL-M4).
pub fn is_tray_tagged(headers: &axum::http::HeaderMap) -> bool {
    use ah_rest_api_contract::tray_traffic::{TRAY_CLIENT_HEADER, TRAY_CLIENT_VALUE};
    headers.get_all(TRAY_CLIENT_HEADER).iter().count() == 1
        && headers.get(TRAY_CLIENT_HEADER).is_some_and(|value| value == TRAY_CLIENT_VALUE)
}

/// Middleware: begin activity at arrival, and tie its end to the response body.
/// Tray traffic ([`is_tray_traffic`]) is not activity: it is served without
/// touching the observer.
pub(crate) async fn observe_request(
    State(observer): State<Arc<dyn RequestActivityObserver>>,
    mut request: Request,
    next: Next,
) -> Response {
    if is_tray_traffic(&request) {
        return next.run(request).await;
    }
    request.extensions_mut().insert(UpgradeActivity(Arc::clone(&observer)));
    let token = observer.request_started();
    let response = next.run(request).await;
    response.map(|inner| {
        Body::new(TokenBody {
            inner,
            _token: token,
        })
    })
}

/// A response body that holds an [`ActivityToken`] until it is dropped and
/// otherwise forwards every frame, end-of-stream flag and size hint unchanged.
struct TokenBody {
    inner: Body,
    _token: ActivityToken,
}

impl HttpBody for TokenBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        // Both fields are `Unpin`, so the body may be projected directly.
        Pin::new(&mut self.get_mut().inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

#[cfg(test)]
mod tests {
    //! Drives the middleware through a real axum router with `tower::oneshot`;
    //! the observer is a counter, the thing under test being when its token is
    //! released.

    use super::*;
    use axum::Router;
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt as _;

    #[derive(Default)]
    struct Counter {
        open: Arc<AtomicUsize>,
    }

    struct Token(Arc<AtomicUsize>);

    impl Drop for Token {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl RequestActivityObserver for Counter {
        fn request_started(&self) -> ActivityToken {
            self.open.fetch_add(1, Ordering::SeqCst);
            Box::new(Token(self.open.clone()))
        }
    }

    #[tokio::test]
    async fn a_request_is_open_until_its_body_is_consumed_or_dropped() {
        let counter = Counter::default();
        let open = counter.open.clone();
        let observer: Arc<dyn RequestActivityObserver> = Arc::new(counter);
        let app = Router::new().route("/", get(|| async { "hello" })).layer(
            axum::middleware::from_fn_with_state(observer, observe_request),
        );

        let response = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            open.load(Ordering::SeqCst),
            1,
            "the response body is still unsent"
        );
        assert_eq!(
            HttpBody::size_hint(response.body()).exact(),
            Some(5),
            "the wrapper keeps the body's size, so Content-Length survives"
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&bytes[..], b"hello");
        assert_eq!(open.load(Ordering::SeqCst), 0, "consumed and dropped");

        let response = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(open.load(Ordering::SeqCst), 1);
        drop(response);
        assert_eq!(
            open.load(Ordering::SeqCst),
            0,
            "a body dropped unsent ends the request"
        );
    }

    /// A router with the paths the tray tag is about, each answering every
    /// method, behind the real middleware, so that what is asserted is the
    /// middleware's decision and not a route's.
    fn tray_router(observer: Arc<dyn RequestActivityObserver>) -> Router {
        use axum::routing::any;
        Router::new()
            .route("/api/v1/metrics/tokens", any(|| async { "frame" }))
            .route("/api/v1/metrics/tokens/", any(|| async { "frame" }))
            .route("/api/v1/metrics/tokensx", any(|| async { "frame" }))
            .route("/api/v1/feedback-deliveries", any(|| async { "{}" }))
            .route("/api/v1/fleet/balance", any(|| async { "{}" }))
            .route("/api/v1/fleet/balance/", any(|| async { "{}" }))
            .route("/api/v1/fleet/balance/history", any(|| async { "{}" }))
            .route("/api/v1/fleet/events", any(|| async { "frame" }))
            .route("/api/v1/fleet/eventsx", any(|| async { "frame" }))
            .route("/api/v1/fleet/remedies", any(|| async { "{}" }))
            .route("/api/v1/fleet/remedies/:id", any(|| async { "{}" }))
            .route("/api/v1/fleet/remedies/:id/dismiss", any(|| async { "{}" }))
            .route("/api/v1/sessions", any(|| async { "[]" }))
            .route("/api/v1/tasks", any(|| async { "{}" }))
            .layer(axum::middleware::from_fn_with_state(
                observer,
                observe_request,
            ))
    }

    /// Send one request through `app` and report how many requests the
    /// observer counts while its response is still unsent.
    async fn open_during(method: &str, uri: &str, tag: Option<&str>) -> usize {
        let counter = Counter::default();
        let open = counter.open.clone();
        let app = tray_router(Arc::new(counter));
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(tag) = tag {
            request = request.header(ah_rest_api_contract::tray_traffic::TRAY_CLIENT_HEADER, tag);
        }
        let response = app.oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        assert!(
            response.status().is_success(),
            "{method} {uri} reached its route"
        );
        let counted = open.load(Ordering::SeqCst);
        drop(response);
        assert_eq!(
            open.load(Ordering::SeqCst),
            0,
            "the token is released with the body"
        );
        counted
    }

    const TRAY: Option<&str> = Some(ah_rest_api_contract::tray_traffic::TRAY_CLIENT_VALUE);

    /// The behaviour STL-M3 asks for: a request tagged as the tray feed is not
    /// activity, an ordinary request to the same endpoint is.
    #[tokio::test]
    async fn test_tray_feed_requests_do_not_hold_the_daemon_awake() {
        assert_eq!(
            open_during("GET", "/api/v1/metrics/tokens", TRAY).await,
            0,
            "the tray's activity stream is not activity"
        );
        assert_eq!(
            open_during("GET", "/api/v1/feedback-deliveries?channel=tray", TRAY).await,
            0,
            "the tray's feedback poll is not activity"
        );
        assert_eq!(
            open_during("GET", "/api/v1/metrics/tokens", None).await,
            1,
            "the same stream from any other client is activity (the WebUI's)"
        );
        assert_eq!(
            open_during("GET", "/api/v1/feedback-deliveries?channel=tray", None).await,
            1,
            "the same poll without the tag is activity"
        );
    }

    /// FBAL-M3 (Auto-Daemonization.md, Tray traffic, amended 2026-12-07): the
    /// fleet popup's reads, the balance snapshot (with or without `detail`)
    /// and the fleet event stream, are not activity when the tray tags them,
    /// and are activity from any other client.
    #[tokio::test]
    async fn test_tray_fleet_popup_reads_do_not_hold_the_daemon_awake() {
        for uri in [
            "/api/v1/fleet/balance",
            "/api/v1/fleet/balance?detail=accounts,executors",
            "/api/v1/fleet/events",
        ] {
            assert_eq!(
                open_during("GET", uri, TRAY).await,
                0,
                "the tray's GET {uri} is not activity"
            );
            assert_eq!(
                open_during("GET", uri, None).await,
                1,
                "GET {uri} without the tag is activity"
            );
        }
    }

    /// FBAL-M4: the popup's read of the offered remedies (the projection,
    /// which carries no price) is not activity when the tray tags it, and is
    /// from any other client. The other remedies reads (the full records,
    /// one record) and the dismissal are activity, tag or not.
    #[tokio::test]
    async fn test_tray_offered_remedies_read_does_not_hold_the_daemon_awake() {
        let uri = "/api/v1/fleet/remedies?status=offered";
        assert_eq!(
            open_during("GET", uri, TRAY).await,
            0,
            "the tray's GET {uri}"
        );
        assert_eq!(open_during("GET", uri, None).await, 1, "GET {uri} untagged");
        for (method, uri) in [
            ("GET", "/api/v1/fleet/remedies"),
            ("GET", "/api/v1/fleet/remedies?status=proposed"),
            ("GET", "/api/v1/fleet/remedies?status=offeredx"),
            (
                "GET",
                "/api/v1/fleet/remedies/rem_01JD0000000000000000000004",
            ),
            ("POST", "/api/v1/fleet/remedies?status=offered"),
            (
                "POST",
                "/api/v1/fleet/remedies/rem_01JD0000000000000000000004/dismiss",
            ),
        ] {
            assert_eq!(
                open_during(method, uri, TRAY).await,
                1,
                "{method} {uri} with the tray tag still counts"
            );
        }
    }

    /// The tag cannot hide real work: it is ignored off the read-only feed
    /// endpoints and on any method but GET.
    #[tokio::test]
    async fn the_tray_tag_is_ignored_everywhere_but_the_feed_reads() {
        for (method, uri) in [
            ("POST", "/api/v1/tasks"),
            ("GET", "/api/v1/sessions"),
            ("POST", "/api/v1/sessions"),
            ("POST", "/api/v1/metrics/tokens"),
            ("POST", "/api/v1/feedback-deliveries?channel=tray"),
            ("DELETE", "/api/v1/feedback-deliveries?channel=tray"),
            ("GET", "/api/v1/feedback-deliveries?channel=webui"),
            ("GET", "/api/v1/feedback-deliveries"),
            ("GET", "/api/v1/metrics/tokens/"),
            ("GET", "/api/v1/metrics/tokensx"),
            ("POST", "/api/v1/fleet/balance"),
            ("PUT", "/api/v1/fleet/balance"),
            ("POST", "/api/v1/fleet/events"),
            ("GET", "/api/v1/fleet/balance/"),
            ("GET", "/api/v1/fleet/balance/history"),
            ("GET", "/api/v1/fleet/eventsx"),
        ] {
            assert_eq!(
                open_during(method, uri, TRAY).await,
                1,
                "{method} {uri} with the tray tag still counts"
            );
        }
    }

    /// Only the exact tag counts; a near miss is an ordinary request.
    #[tokio::test]
    async fn only_the_exact_tray_value_is_honoured() {
        for tag in ["web", "tray2", "", "tray, web", "Tray"] {
            for uri in [
                "/api/v1/metrics/tokens",
                "/api/v1/fleet/balance",
                "/api/v1/fleet/events",
            ] {
                assert_eq!(
                    open_during("GET", uri, Some(tag)).await,
                    1,
                    "GET {uri} with tag {tag:?}"
                );
            }
        }
    }

    /// A WebSocket is never tray traffic: a tagged upgrade at a feed path still
    /// holds the observer until the socket closes.
    #[tokio::test]
    async fn a_tagged_websocket_upgrade_still_holds() {
        use axum::extract::ws::WebSocketUpgrade;
        use futures::SinkExt as _;
        use futures::StreamExt as _;
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        let counter = Counter::default();
        let open = counter.open.clone();
        let observer: Arc<dyn RequestActivityObserver> = Arc::new(counter);
        let app = Router::new()
            .route(
                "/api/v1/metrics/tokens",
                get(
                    |ws: WebSocketUpgrade,
                     activity: Option<axum::Extension<UpgradeActivity>>| async move {
                        let held = hold_upgraded(activity);
                        ws.on_upgrade(move |mut socket| async move {
                            let _held = held;
                            while let Some(Ok(_)) = socket.recv().await {}
                        })
                    },
                ),
            )
            .layer(axum::middleware::from_fn_with_state(observer, observe_request));
        let addr = serve(app).await;
        let mut request =
            format!("ws://{addr}/api/v1/metrics/tokens").into_client_request().unwrap();
        request.headers_mut().insert(
            ah_rest_api_contract::tray_traffic::TRAY_CLIENT_HEADER,
            ah_rest_api_contract::tray_traffic::TRAY_CLIENT_VALUE.parse().unwrap(),
        );
        let (mut client, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            open.load(Ordering::SeqCst),
            1,
            "the tagged socket is open and counts"
        );
        client.close(None).await.unwrap();
        while client.next().await.is_some() {}
        let _ = client.flush().await;
        assert!(settles_at(&open, 0).await, "the socket closed");
    }

    /// Serve `app` on an ephemeral loopback port: the SSE and WebSocket cases
    /// need a real connection, which `oneshot` does not have.
    async fn serve(app: Router) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    async fn settles_at(open: &AtomicUsize, expected: usize) -> bool {
        for _ in 0..100 {
            if open.load(Ordering::SeqCst) == expected {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        open.load(Ordering::SeqCst) == expected
    }

    /// An open SSE subscription is one open request for as long as the client
    /// keeps it, and ends when the client goes away.
    #[tokio::test]
    async fn an_open_sse_stream_holds_until_the_client_leaves() {
        use axum::response::sse::{Event, Sse};
        let counter = Counter::default();
        let open = counter.open.clone();
        let observer: Arc<dyn RequestActivityObserver> = Arc::new(counter);
        let app = Router::new()
            .route(
                "/events",
                get(|| async {
                    let first = futures::stream::once(async {
                        Ok::<_, std::convert::Infallible>(Event::default().data("hello"))
                    });
                    Sse::new(futures::StreamExt::chain(first, futures::stream::pending()))
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                observer,
                observe_request,
            ));
        let addr = serve(app).await;

        let mut response = reqwest::get(format!("http://{addr}/events")).await.unwrap();
        let first = response.chunk().await.unwrap().expect("the first event");
        assert!(String::from_utf8_lossy(&first).contains("hello"));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(open.load(Ordering::SeqCst), 1, "the stream is still open");
        drop(response);
        assert!(
            settles_at(&open, 0).await,
            "the client left; the stream ended"
        );
    }

    /// The fleet event stream is Server-Sent Events, an ordinary `GET` whose
    /// response stays open, not a WebSocket upgrade (it carries no `Upgrade`
    /// header): tagged by the tray it is not activity for as long as it is
    /// open, and the same stream untagged holds the daemon awake.
    #[tokio::test]
    async fn a_tagged_fleet_event_stream_does_not_hold_the_daemon_awake() {
        use ah_rest_api_contract::tray_traffic::{TRAY_CLIENT_HEADER, TRAY_CLIENT_VALUE};
        use axum::response::sse::{Event, Sse};
        let counter = Counter::default();
        let open = counter.open.clone();
        let observer: Arc<dyn RequestActivityObserver> = Arc::new(counter);
        let app = Router::new()
            .route(
                ah_rest_api_contract::fleet_balance::FLEET_EVENTS_PATH,
                get(|| async {
                    let first = futures::stream::once(async {
                        Ok::<_, std::convert::Infallible>(
                            Event::default().event("balance").data("{}"),
                        )
                    });
                    Sse::new(futures::StreamExt::chain(first, futures::stream::pending()))
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                observer,
                observe_request,
            ));
        let addr = serve(app).await;
        let url = format!("http://{addr}/api/v1/fleet/events");

        let mut tagged = reqwest::Client::new()
            .get(&url)
            .header(TRAY_CLIENT_HEADER, TRAY_CLIENT_VALUE)
            .send()
            .await
            .unwrap();
        let first = tagged.chunk().await.unwrap().expect("the first event");
        assert!(String::from_utf8_lossy(&first).contains("balance"));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            open.load(Ordering::SeqCst),
            0,
            "the tray's open fleet event stream is not activity"
        );

        let mut untagged = reqwest::get(&url).await.unwrap();
        let first = untagged.chunk().await.unwrap().expect("the first event");
        assert!(String::from_utf8_lossy(&first).contains("balance"));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            open.load(Ordering::SeqCst),
            1,
            "the same stream from another client is activity"
        );
        drop(untagged);
        drop(tagged);
        assert!(settles_at(&open, 0).await, "the untagged stream ended");
    }

    /// A WebSocket's 101 response ends at once; the upgraded connection is held
    /// by the token its handler takes with [`hold_upgraded`], until it closes.
    #[tokio::test]
    async fn an_upgraded_websocket_holds_until_it_closes() {
        use axum::extract::ws::WebSocketUpgrade;
        use futures::{SinkExt as _, StreamExt as _};
        let counter = Counter::default();
        let open = counter.open.clone();
        let observer: Arc<dyn RequestActivityObserver> = Arc::new(counter);
        let app = Router::new()
            .route(
                "/ws",
                get(
                    |ws: WebSocketUpgrade,
                     activity: Option<axum::Extension<UpgradeActivity>>| async move {
                        let held = hold_upgraded(activity);
                        ws.on_upgrade(move |mut socket| async move {
                            let _held = held;
                            while let Some(Ok(_)) = socket.recv().await {}
                        })
                    },
                ),
            )
            .layer(axum::middleware::from_fn_with_state(observer, observe_request));
        let addr = serve(app).await;

        let (mut client, _) =
            tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(
            open.load(Ordering::SeqCst),
            1,
            "the upgraded connection is open, though its 101 response has ended"
        );
        client.close(None).await.unwrap();
        while client.next().await.is_some() {}
        let _ = client.flush().await;
        assert!(settles_at(&open, 0).await, "the socket closed");
    }
}
