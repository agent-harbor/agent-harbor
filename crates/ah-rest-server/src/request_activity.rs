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

/// Middleware: begin activity at arrival, and tie its end to the response body.
pub(crate) async fn observe_request(
    State(observer): State<Arc<dyn RequestActivityObserver>>,
    request: Request,
    next: Next,
) -> Response {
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
}
