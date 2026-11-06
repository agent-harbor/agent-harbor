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

/// Middleware: begin activity at arrival, and tie its end to the response body.
pub(crate) async fn observe_request(
    State(observer): State<Arc<dyn RequestActivityObserver>>,
    mut request: Request,
    next: Next,
) -> Response {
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
