// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request timing and the metrics endpoint (Hub Hot-Path Performance HHP-M1,
//! `specs/REST-Service/API.md` HPA-AREQ2).
//!
//! Every request routed by the REST application is measured by
//! [`request_metrics_middleware`]:
//!
//! - `ah_hub_http_request_duration_seconds{method,route}`: arrival to response
//!   head (for a stream, until it starts);
//! - `ah_hub_http_requests_in_flight{route}`: until the response body ends or
//!   is dropped, so an open stream is in flight;
//! - `ah_hub_http_requests_total{method,route,status_class}`: counted when
//!   the body ends, so a stream counts when it closes.
//!
//! `route` is the matched route template with `{name}` captures
//! (`/api/v1/sessions/{id}/events`), `unmatched` when no route matched: never
//! a raw path. A request slower than its route's HPA-AREQ2 target (250 ms when
//! it has none) is logged at INFO under [`ah_hub_metrics::PERF_TARGET`], which
//! reaches stderr and the journal. The handler and every poll of the body run
//! with the request's [`TaskContext`] current, so pool waits are attributed to
//! the request and a poll that blocks a worker is reported with its route.
//!
//! The metrics are served at `GET /metrics` on a listener of their own
//! (`ServerConfig::metrics_listen`), never on the API listeners: they carry no
//! credential and no per-session or per-user label.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use ah_hub_metrics::context::{REQUEST_API, enter};
use ah_hub_metrics::registry::{Counter, Gauge};
use ah_hub_metrics::{Instrumented, PERF_TARGET, TaskContext, hub, status_class};
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{MatchedPath, Request};
use axum::http::{Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// The `route` label of a request no route matched.
pub const UNMATCHED_ROUTE: &str = "unmatched";

/// The slow-request threshold of a route without an HPA-AREQ2 target.
pub const DEFAULT_SLOW_REQUEST: Duration = Duration::from_millis(250);

/// Slow-request lines logged per second at most; the rest are counted and the
/// count is reported on the next line logged.
const SLOW_LINES_PER_SECOND: u64 = 20;

/// The HPA-AREQ2 p99 target of a route, which is its slow-request threshold.
pub fn route_target(method: &Method, route: &str) -> Duration {
    let ms = match (method.as_str(), route) {
        ("POST", "/api/v1/sessions/{id}/recording/append") => 10,
        // A follower's subscription: the first event within 50 ms.
        ("GET", "/api/v1/sessions/{id}/events") => 50,
        // A late joiner's page of history at any offset.
        ("GET", "/api/v1/sessions/{id}/events/history") => 200,
        // A history page (100 ms); the running list's 20 ms is measured by
        // the harness, which can tell the two apart.
        ("GET", "/api/v1/sessions") => 100,
        ("GET", "/api/v1/inbox") => 50,
        _ => return DEFAULT_SLOW_REQUEST,
    };
    Duration::from_millis(ms)
}

/// The `route` label of a matched path: axum's `:name` and `*name` captures
/// written as `{name}` and `{*name}`, the form the specs and dashboards use.
pub fn route_label(matched: Option<&str>) -> Arc<str> {
    let Some(path) = matched else {
        return Arc::from(UNMATCHED_ROUTE);
    };
    if !path.contains([':', '*']) {
        return Arc::from(path);
    }
    let mut label = String::with_capacity(path.len() + 8);
    for (i, segment) in path.split('/').enumerate() {
        if i > 0 {
            label.push('/');
        }
        if let Some(name) = segment.strip_prefix(':') {
            label.push('{');
            label.push_str(name);
            label.push('}');
        } else if let Some(name) = segment.strip_prefix('*') {
            label.push_str("{*");
            label.push_str(name);
            label.push('}');
        } else {
            label.push_str(segment);
        }
    }
    Arc::from(label)
}

/// Names the client a request's `Authorization` header presents, for the
/// slow-request and 5xx lines (HF-reqid): the server installs its
/// `AuthConfig::client_name_of` ([`install_client_namer`]). It returns a NAME
/// (a named API key's, or the one a session was exchanged for), never the
/// credential.
type ClientNamer = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;
static CLIENT_NAMER: std::sync::OnceLock<ClientNamer> = std::sync::OnceLock::new();

/// Install how the slow-request and 5xx lines name a request's client (once;
/// later calls are ignored).
pub fn install_client_namer(namer: impl Fn(&str) -> Option<String> + Send + Sync + 'static) {
    let _ = CLIENT_NAMER.set(Box::new(namer));
}

/// Who sent a request, as far as a log line may say (HF-reqid, 0.6.18: a
/// production 503 named neither its session nor its client). The credential
/// is kept only to be NAMED when a line is logged, and is never logged.
struct Caller {
    request_id: String,
    /// The path segment at the route's `{id}` (or `{session_id}`).
    session_id: String,
    /// The TCP peer the connection came from (the load balancer, when the
    /// hub sits behind one).
    peer: String,
    /// The first `X-Forwarded-For` entry: CLIENT-SUPPLIED, not verified. A
    /// proxy in front of the hub sets it, but anyone who reaches the hub
    /// directly can write any value there; read it with `peer`.
    forwarded_for: String,
    /// Kept only to be named ([`Caller::client`]); never logged.
    authorization: Option<axum::http::HeaderValue>,
}

impl Caller {
    fn of(request: &Request, route: &str) -> Self {
        let peer = request
            .extensions()
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|info| info.0.to_string())
            .unwrap_or_default();
        let forwarded_for = request
            .headers()
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(|first| loggable(first.trim(), 64))
            .unwrap_or_default();
        Self {
            request_id: request
                .headers()
                .get("x-request-id")
                .and_then(|value| value.to_str().ok())
                .map(|id| loggable(id, 64))
                .unwrap_or_default(),
            session_id: path_param(route, request.uri().path(), &["{id}", "{session_id}"]),
            peer,
            forwarded_for,
            authorization: request.headers().get(header::AUTHORIZATION).cloned(),
        }
    }

    /// The client the credential names: its name, `unnamed` for a valid or
    /// unknown credential that names none, `none` without a credential.
    fn client(&self) -> String {
        let Some(authorization) = self.authorization.as_ref() else {
            return "none".to_string();
        };
        let named = authorization
            .to_str()
            .ok()
            .zip(CLIENT_NAMER.get())
            .and_then(|(authorization, namer)| namer(authorization));
        named.map_or_else(|| "unnamed".to_string(), |name| loggable(&name, 64))
    }
}

/// The path segment where the route template has one of `params` (`{id}`),
/// for a log line; empty when it has none.
fn path_param(route: &str, path: &str, params: &[&str]) -> String {
    route
        .split('/')
        .zip(path.split('/'))
        .find(|(template, _)| params.contains(template))
        .map(|(_, value)| loggable(value, 128))
        .unwrap_or_default()
}

/// `value` as a log field: at most `max` characters of `[A-Za-z0-9._:-]`,
/// anything else replaced, so a field can't forge or break a line.
fn loggable(value: &str, max: usize) -> String {
    value
        .chars()
        .take(max)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Measure one request (see the module documentation).
pub async fn request_metrics_middleware(request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().clone();
    let route = route_label(request.extensions().get::<MatchedPath>().map(MatchedPath::as_str));
    let caller = Caller::of(&request, &route);

    let metrics = hub();
    let in_flight = metrics.http_requests_in_flight.with(&[&route]);
    in_flight.inc();
    // Decremented and counted when the body ends, or here if the handler
    // future is dropped before it answers (the client went away).
    let mut finish = Finish {
        in_flight,
        method: method.clone(),
        route: Arc::clone(&route),
        status: None,
    };

    let context = TaskContext::new(REQUEST_API, format!("{method} {route}"));
    let response = Instrumented::new(next.run(request), Arc::clone(&context), "handler").await;
    let elapsed = started.elapsed();
    let status = response.status().as_u16();

    metrics
        .http_request_duration_seconds
        .with(&[method.as_str(), &route])
        .observe_duration(elapsed);

    let target = route_target(&method, &route);
    if elapsed > target {
        log_slow_request(&method, &route, status, elapsed, target, &context, &caller);
    } else if status >= 500 {
        // HF-reqid: every 5xx names its session and client, slow or not (a
        // slow one is in the slow-request line).
        tracing::info!(
            target: PERF_TARGET,
            route = route.as_ref(),
            method = method.as_str(),
            status,
            duration_ms = round_ms(elapsed),
            request_id = caller.request_id.as_str(),
            session_id = caller.session_id.as_str(),
            peer = caller.peer.as_str(),
            forwarded_for = caller.forwarded_for.as_str(),
            client = caller.client().as_str(),
            "server error response"
        );
    }

    finish.status = Some(status);
    let (parts, body) = response.into_parts();
    let body = Body::new(MeteredBody {
        inner: body,
        context,
        _finish: finish,
    });
    Response::from_parts(parts, body)
}

fn log_slow_request(
    method: &Method,
    route: &str,
    status: u16,
    elapsed: Duration,
    target: Duration,
    context: &TaskContext,
    caller: &Caller,
) {
    let Some(suppressed) = slow_line_budget() else {
        return;
    };
    let pool_wait = context.pool_wait();
    let pool_wait_share = if elapsed.is_zero() {
        0.0
    } else {
        (pool_wait.as_secs_f64() / elapsed.as_secs_f64()).min(1.0)
    };
    tracing::info!(
        target: PERF_TARGET,
        route,
        method = method.as_str(),
        status,
        duration_ms = round_ms(elapsed),
        target_ms = round_ms(target),
        pool_wait_ms = round_ms(pool_wait),
        pool_wait_share = (pool_wait_share * 1000.0).round() / 1000.0,
        pool_acquisitions = context.acquisitions(),
        request_id = caller.request_id.as_str(),
        session_id = caller.session_id.as_str(),
        peer = caller.peer.as_str(),
        forwarded_for = caller.forwarded_for.as_str(),
        client = caller.client().as_str(),
        suppressed,
        "slow request"
    );
}

fn round_ms(duration: Duration) -> f64 {
    (duration.as_secs_f64() * 10_000.0).round() / 10.0
}

/// Whether a slow-request line may be logged now; if so, how many were
/// suppressed since the last one.
fn slow_line_budget() -> Option<u64> {
    static WINDOW: AtomicU64 = AtomicU64::new(0);
    static USED: AtomicU64 = AtomicU64::new(0);
    static SUPPRESSED: AtomicU64 = AtomicU64::new(0);
    static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

    let second = EPOCH.elapsed().as_secs() + 1;
    if WINDOW.swap(second, Ordering::Relaxed) != second {
        USED.store(0, Ordering::Relaxed);
    }
    if USED.fetch_add(1, Ordering::Relaxed) < SLOW_LINES_PER_SECOND {
        Some(SUPPRESSED.swap(0, Ordering::Relaxed))
    } else {
        SUPPRESSED.fetch_add(1, Ordering::Relaxed);
        None
    }
}

/// Ends a request's accounting when dropped: with the response body, or with
/// the handler future if it never answered.
struct Finish {
    in_flight: Arc<Gauge>,
    method: Method,
    route: Arc<str>,
    /// `None` until the handler answered. A request dropped before that (the
    /// client went away) had no status: it leaves the in-flight gauge and is
    /// not counted.
    status: Option<u16>,
}

impl Drop for Finish {
    fn drop(&mut self) {
        self.in_flight.dec();
        if let Some(status) = self.status {
            let counter: Arc<Counter> = hub().http_requests_total.with(&[
                self.method.as_str(),
                &self.route,
                status_class(status),
            ]);
            counter.inc();
        }
    }
}

/// A response body whose polls run with the request's context current, and
/// whose end (or drop) finishes the request's accounting.
struct MeteredBody {
    inner: Body,
    context: Arc<TaskContext>,
    _finish: Finish,
}

impl HttpBody for MeteredBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        let context = Arc::clone(&this.context);
        enter(&context, "body", || {
            Pin::new(&mut this.inner).poll_frame(cx)
        })
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.inner.size_hint()
    }
}

/// Export the connection counts of `pool` as `pool` at each scrape:
/// `ah_hub_db_pool_connections{pool,state}` and
/// `ah_hub_db_pool_max_connections{pool}`. Registering a name again replaces
/// the earlier pool.
pub fn register_pool(name: &'static str, pool: sqlx::AnyPool) {
    hub().collectors.register(format!("pool:{name}"), move || {
        let metrics = hub();
        let size = pool.size();
        let idle = u32::try_from(pool.num_idle()).unwrap_or(u32::MAX).min(size);
        let max = pool.options().get_max_connections();
        metrics.db_pool_connections.with(&[name, "in_use"]).set(f64::from(size - idle));
        metrics.db_pool_connections.with(&[name, "idle"]).set(f64::from(idle));
        metrics.db_pool_max_connections.with(&[name]).set(f64::from(max));
    });
}

/// Export the pools of the server's databases: `main` (the writer), `read`
/// (a SQLite file database's read-only connections) and `worker` (the
/// background services' pool, when it is not `main`).
pub fn register_database_pools(db: &ah_local_db::Database, background_db: &ah_local_db::Database) {
    register_pool("main", db.pool().clone());
    if !same_pool(db.read_pool(), db.pool()) {
        register_pool("read", db.read_pool().clone());
    }
    if !same_pool(background_db.pool(), db.pool()) {
        register_pool("worker", background_db.pool().clone());
    }
}

fn same_pool(a: &sqlx::AnyPool, b: &sqlx::AnyPool) -> bool {
    // A pool's clones share one connect-options allocation.
    std::ptr::eq(a.connect_options().as_ref(), b.connect_options().as_ref())
}

/// Count one operation the database admission gate shed
/// (`ah_hub_db_admission_shed_total{class}`; `class` is `new_work` or
/// `safety_control`, as `ah_local_db::OperationClass`).
pub fn count_admission_shed(class: &'static str) {
    hub().db_admission_shed_total.with(&[class]).inc();
}

/// `GET /metrics`: every metric in the Prometheus text format.
pub async fn metrics_handler() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, ah_hub_metrics::CONTENT_TYPE)],
        hub().render(),
    )
}

/// The router of the metrics listener.
pub fn metrics_router() -> axum::Router {
    axum::Router::new().route("/metrics", axum::routing::get(metrics_handler))
}

/// Serve [`metrics_router`] on `listener` until the returned task is aborted.
pub fn spawn_metrics_listener(listener: tokio::net::TcpListener) -> tokio::task::JoinHandle<()> {
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(target: PERF_TARGET, %addr, "serving metrics at /metrics");
    }
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, metrics_router()).await {
            tracing::warn!(%error, "the metrics listener stopped");
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_labels_use_braced_captures() {
        let label = |path: &str| route_label(Some(path)).to_string();
        assert_eq!(
            label("/api/v1/sessions/:id/recording/append"),
            "/api/v1/sessions/{id}/recording/append"
        );
        assert_eq!(label("/files/*rest"), "/files/{*rest}");
        assert_eq!(label("/api/v1/inbox"), "/api/v1/inbox");
        assert_eq!(&*route_label(None), UNMATCHED_ROUTE);
    }

    #[test]
    fn targets_follow_hpa_areq2() {
        assert_eq!(
            route_target(&Method::POST, "/api/v1/sessions/{id}/recording/append"),
            Duration::from_millis(10)
        );
        assert_eq!(
            route_target(&Method::GET, "/api/v1/inbox"),
            Duration::from_millis(50)
        );
        assert_eq!(
            route_target(&Method::GET, "/api/v1/other"),
            DEFAULT_SLOW_REQUEST
        );
    }

    /// Log lines written while the guard returned by [`capture_logs`] lives.
    #[derive(Clone, Default)]
    struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    impl Captured {
        fn lines(&self, containing: &str) -> Vec<String> {
            String::from_utf8_lossy(&self.0.lock().unwrap())
                .lines()
                .filter(|line| line.contains(containing))
                .map(str::to_owned)
                .collect()
        }
    }

    /// Capture this thread's INFO and above (a current-thread test runtime
    /// polls everything on it).
    fn capture_logs() -> (Captured, tracing::subscriber::DefaultGuard) {
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .finish();
        (captured, tracing::subscriber::set_default(subscriber))
    }

    fn test_app() -> axum::Router {
        use axum::routing::get;
        axum::Router::new()
            .route(
                "/test/perf/slow/:id",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    "slow"
                }),
            )
            .route("/test/perf/fast/:id", get(|| async { "fast" }))
            .route(
                "/test/perf/fail/:id",
                get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
            )
            .route(
                "/test/perf/block/:id",
                get(|| async {
                    // Blocks its worker: the defect the watchdog reports.
                    std::thread::sleep(Duration::from_millis(300));
                    "blocked"
                }),
            )
            .layer(axum::middleware::from_fn(request_metrics_middleware))
    }

    async fn get_to_end(app: &axum::Router, path: &str) -> u16 {
        use tower::ServiceExt as _;
        let request = Request::get(path).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        status
    }

    #[tokio::test]
    async fn slow_request_is_logged_at_info_with_route_and_latency() {
        let (logs, _guard) = capture_logs();
        let app = test_app();
        let total = |route: &str| {
            hub()
                .http_requests_total
                .get(&["GET", route, "2xx"])
                .map_or(0, |counter| counter.get())
        };
        let (slow_before, fast_before) =
            (total("/test/perf/slow/{id}"), total("/test/perf/fast/{id}"));

        assert_eq!(get_to_end(&app, "/test/perf/slow/s-1f2e3d").await, 200);
        assert_eq!(get_to_end(&app, "/test/perf/fast/s-1f2e3d").await, 200);

        let slow = logs.lines("slow request");
        assert_eq!(
            slow.len(),
            1,
            "one line, for the slow request only: {slow:?}"
        );
        let line = &slow[0];
        assert!(line.contains(" INFO "), "{line}");
        assert!(line.contains("route=\"/test/perf/slow/{id}\""), "{line}");
        assert!(line.contains("method=\"GET\""), "{line}");
        assert!(line.contains("status=200"), "{line}");
        assert!(line.contains("duration_ms=3"), "about 300 ms: {line}");
        assert!(line.contains("pool_wait_share="), "{line}");
        assert!(line.contains("request_id="), "{line}");
        // HF-reqid: the {id} as its own field, never the raw path.
        assert!(line.contains("session_id=\"s-1f2e3d\""), "{line}");
        assert!(
            !line.contains("/test/perf/slow/s-1f2e3d"),
            "never the raw path: {line}"
        );

        assert_eq!(total("/test/perf/slow/{id}"), slow_before + 1);
        assert_eq!(total("/test/perf/fast/{id}"), fast_before + 1);
        let in_flight = hub().http_requests_in_flight.get(&["/test/perf/slow/{id}"]).unwrap();
        assert_eq!(
            in_flight.get(),
            0.0,
            "the request left flight with its body"
        );
        let rendered = hub().render();
        assert!(
            rendered.contains(
                "ah_hub_http_request_duration_seconds_bucket{method=\"GET\",route=\"/test/perf/slow/{id}\",le=\"0.25\"}"
            ),
            "{rendered}"
        );
    }

    #[tokio::test]
    async fn metrics_listener_serves_the_text_format() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = spawn_metrics_listener(listener);
        hub().history_loads_total.with(&["test_listener", "test", "", ""]).inc();

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /metrics HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        server.abort();

        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(
            response.contains("content-type: text/plain; version=0.0.4; charset=utf-8"),
            "{response}"
        );
        assert!(
            response.contains("# TYPE ah_hub_history_loads_total counter"),
            "{response}"
        );
        assert!(
            response
                .contains("ah_hub_history_loads_total{source=\"test_listener\",caller=\"test\"} 1"),
            "{response}"
        );
        assert!(
            response.contains("ah_hub_build_info{version="),
            "{response}"
        );
    }

    #[tokio::test]
    async fn blocked_worker_is_reported_by_the_watchdog() {
        let (logs, _guard) = capture_logs();
        let app = test_app();
        let lateness = || {
            let histogram = hub().runtime_watchdog_lateness_seconds.with(&[]);
            // Ticks later than 100 ms so far.
            let within = histogram
                .cumulative()
                .into_iter()
                .find(|(bound, _)| *bound == 0.1)
                .map_or(0, |(_, count)| count);
            histogram.count() - within
        };
        let late_before = lateness();

        // The test runtime has one thread, which the handler blocks: the
        // watchdog's tick cannot run until the handler returns.
        let watchdog = tokio::spawn(ah_hub_metrics::watchdog::run());
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(get_to_end(&app, "/test/perf/block/s-1").await, 200);
        tokio::time::sleep(Duration::from_millis(150)).await;
        watchdog.abort();

        let stalls = logs.lines("runtime stall");
        assert_eq!(stalls.len(), 1, "one WARN for one stall: {stalls:?}");
        assert!(stalls[0].contains(" WARN "), "{}", stalls[0]);
        assert!(stalls[0].contains("late_ms="), "{}", stalls[0]);
        assert_eq!(
            lateness(),
            late_before + 1,
            "the lateness histogram recorded it"
        );

        // The poll itself is reported with the route that blocked.
        let blocked = logs.lines("blocked worker");
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(
            blocked[0].contains("unit=\"GET /test/perf/block/{id}\""),
            "{}",
            blocked[0]
        );
        assert!(blocked[0].contains("phase=\"handler\""), "{}", blocked[0]);
    }

    /// HF-reqid (0.6.18: a production 503 named neither its session nor its
    /// client): a slow request and a 5xx on an `{id}` route log the session
    /// id, the peer and the client's NAME, never the credential.
    #[tokio::test]
    async fn slow_and_failed_requests_name_their_session_and_client_never_the_credential() {
        use tower::ServiceExt as _;
        const SECRET: &str = "TOPSECRET-hf-reqid-7f3a";
        install_client_namer(|authorization| {
            (authorization == format!("ApiKey {SECRET}")).then(|| "laptop".to_string())
        });
        let (logs, _guard) = capture_logs();
        let app = test_app();
        let send = |path: &'static str| {
            let app = app.clone();
            async move {
                let mut request = Request::get(path)
                    .header(header::AUTHORIZATION, format!("ApiKey {SECRET}"))
                    .header("x-forwarded-for", "203.0.113.7, 10.0.0.1")
                    .body(Body::empty())
                    .unwrap();
                request.extensions_mut().insert(axum::extract::ConnectInfo(
                    std::net::SocketAddr::from(([127, 0, 0, 1], 41234)),
                ));
                let response = app.oneshot(request).await.unwrap();
                let status = response.status().as_u16();
                axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
                status
            }
        };
        assert_eq!(send("/test/perf/slow/sess-42").await, 200);
        assert_eq!(send("/test/perf/fail/sess-43").await, 503);

        let slow = logs.lines("slow request");
        let failed = logs.lines("server error response");
        assert_eq!((slow.len(), failed.len()), (1, 1), "{slow:?} {failed:?}");
        for (line, session) in [(&slow[0], "sess-42"), (&failed[0], "sess-43")] {
            assert!(line.contains(" INFO "), "{line}");
            assert!(
                line.contains(&format!("session_id=\"{session}\"")),
                "{line}"
            );
            assert!(line.contains("peer=\"127.0.0.1:41234\""), "{line}");
            assert!(line.contains("forwarded_for=\"203.0.113.7\""), "{line}");
            assert!(line.contains("client=\"laptop\""), "{line}");
            assert!(!line.contains("TOPSECRET"), "never the credential: {line}");
        }
        assert!(failed[0].contains("status=503"), "{}", failed[0]);

        // No credential: named `none`, still no secret anywhere.
        assert_eq!(get_to_end(&app, "/test/perf/fail/sess-44").await, 503);
        let failed = logs.lines("server error response");
        assert!(
            failed.last().unwrap().contains("client=\"none\""),
            "{failed:?}"
        );
    }
}
