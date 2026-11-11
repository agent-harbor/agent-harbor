// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An in-process OTLP/HTTP collector for tests (feature `test-support`).
//!
//! Why a stand-in rather than a real collector: the tests assert on the exact
//! bytes the exporter puts on the wire (e.g. that a secret's byte sequence
//! appears zero times in the serialized batch). A receiver that stores the raw
//! request bodies is the most direct observation point, it runs in-process
//! without network access, and it implements the real OTLP/HTTP contract
//! (`POST /v1/traces` and `/v1/metrics`, binary protobuf, 200 on success) —
//! the decoding uses the official `opentelemetry-proto` messages.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, any_value};
use opentelemetry_proto::tonic::trace::v1::Span;
use prost::Message;

#[derive(Default)]
struct Received {
    traces: Vec<Vec<u8>>,
    metrics: Vec<Vec<u8>>,
    headers: Vec<HeaderMap>,
    metric_headers: Vec<HeaderMap>,
    paths: Vec<String>,
    fail_with: Option<StatusCode>,
}

/// A running in-process OTLP/HTTP receiver.
#[derive(Clone)]
pub struct OtlpHttpReceiver {
    endpoint: String,
    state: Arc<Mutex<Received>>,
}

impl OtlpHttpReceiver {
    /// Bind `127.0.0.1:0` and serve until the runtime ends.
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(Received::default()));
        // Any path ending in the OTLP signal path is accepted, so a
        // vendor base path (Langfuse's `/api/public/otel`) reaches the same
        // handlers; the full path is recorded.
        async fn dispatch(
            State(state): State<Arc<Mutex<Received>>>,
            uri: axum::http::Uri,
            headers: HeaderMap,
            body: Bytes,
        ) -> StatusCode {
            let path = uri.path().to_string();
            state.lock().unwrap().paths.push(path.clone());
            if path.ends_with("/v1/traces") {
                traces(State(state), headers, body).await
            } else if path.ends_with("/v1/metrics") {
                metrics(State(state), headers, body).await
            } else {
                StatusCode::NOT_FOUND
            }
        }
        async fn traces(
            State(state): State<Arc<Mutex<Received>>>,
            headers: HeaderMap,
            body: Bytes,
        ) -> StatusCode {
            let mut state = state.lock().unwrap();
            if let Some(status) = state.fail_with {
                return status;
            }
            state.headers.push(headers);
            state.traces.push(body.to_vec());
            StatusCode::OK
        }
        async fn metrics(
            State(state): State<Arc<Mutex<Received>>>,
            headers: HeaderMap,
            body: Bytes,
        ) -> StatusCode {
            let mut state = state.lock().unwrap();
            if let Some(status) = state.fail_with {
                return status;
            }
            state.metric_headers.push(headers);
            state.metrics.push(body.to_vec());
            StatusCode::OK
        }
        let app = Router::new().route("/{*path}", post(dispatch)).with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind receiver");
        let address = listener.local_addr().expect("receiver address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            endpoint: format!("http://{address}"),
            state,
        }
    }

    /// The base URL to configure as the exporter's `endpoint`.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Answer every request with `status` (`None`: accept again).
    pub fn fail_with(&self, status: Option<StatusCode>) {
        self.state.lock().unwrap().fail_with = status;
    }

    /// Every accepted `/v1/traces` body, byte for byte.
    pub fn raw_trace_bodies(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().traces.clone()
    }

    /// The request headers of every accepted `/v1/traces` request.
    pub fn trace_request_headers(&self) -> Vec<HeaderMap> {
        self.state.lock().unwrap().headers.clone()
    }

    /// The path of every request received, in order.
    pub fn request_paths(&self) -> Vec<String> {
        self.state.lock().unwrap().paths.clone()
    }

    /// The request headers of every accepted `/v1/metrics` request.
    pub fn metric_request_headers(&self) -> Vec<HeaderMap> {
        self.state.lock().unwrap().metric_headers.clone()
    }

    /// Every span received, decoded.
    pub fn spans(&self) -> Vec<Span> {
        self.raw_trace_bodies()
            .iter()
            .flat_map(|body| {
                ExportTraceServiceRequest::decode(body.as_slice())
                    .expect("valid OTLP trace request")
                    .resource_spans
            })
            .flat_map(|rs| rs.scope_spans)
            .flat_map(|ss| ss.spans)
            .collect()
    }

    /// Every metrics request received, decoded.
    pub fn metrics_requests(&self) -> Vec<ExportMetricsServiceRequest> {
        self.state
            .lock()
            .unwrap()
            .metrics
            .iter()
            .map(|body| {
                ExportMetricsServiceRequest::decode(body.as_slice()).expect("valid OTLP metrics")
            })
            .collect()
    }
}

/// The latest cumulative state of one metric series, as received.
#[derive(Debug, Clone, PartialEq)]
pub struct ReceivedPoint {
    /// The point's attributes, values rendered as strings (ints and doubles
    /// in their `Display` form).
    pub attributes: std::collections::BTreeMap<String, String>,
    /// The value of a `Sum` or `Gauge` point; a histogram's `sum`.
    pub value: f64,
    /// A histogram point's observation count (`None` for sums and gauges).
    pub count: Option<u64>,
    /// The OTLP data kind: `sum`, `gauge` or `histogram`.
    pub kind: &'static str,
    /// For a `sum`: whether it is monotonic.
    pub monotonic: bool,
    /// The metric's unit.
    pub unit: String,
}

fn render_any(value: &AnyValue) -> String {
    match value.value.as_ref() {
        Some(any_value::Value::StringValue(s)) => s.clone(),
        Some(any_value::Value::IntValue(i)) => i.to_string(),
        Some(any_value::Value::DoubleValue(d)) => d.to_string(),
        Some(any_value::Value::BoolValue(b)) => b.to_string(),
        other => format!("{other:?}"),
    }
}

impl OtlpHttpReceiver {
    /// Every accepted `/v1/metrics` body, byte for byte.
    pub fn raw_metric_bodies(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().metrics.clone()
    }

    /// The latest received point of every series of metric `name` (later
    /// requests replace earlier points of the same attribute set, which is
    /// what cumulative temporality means).
    pub fn latest_points(&self, name: &str) -> Vec<ReceivedPoint> {
        use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
        let number = |value: &Option<number_data_point::Value>| match value {
            Some(number_data_point::Value::AsInt(i)) => *i as f64,
            Some(number_data_point::Value::AsDouble(d)) => *d,
            None => f64::NAN,
        };
        let attrs = |kvs: &[opentelemetry_proto::tonic::common::v1::KeyValue]| {
            kvs.iter()
                .map(|kv| {
                    (
                        kv.key.clone(),
                        kv.value.as_ref().map(render_any).unwrap_or_default(),
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let mut latest: Vec<ReceivedPoint> = Vec::new();
        let mut upsert = |point: ReceivedPoint| match latest
            .iter_mut()
            .find(|p| p.attributes == point.attributes)
        {
            Some(existing) => *existing = point,
            None => latest.push(point),
        };
        for request in self.metrics_requests() {
            for metric in request
                .resource_metrics
                .iter()
                .flat_map(|r| &r.scope_metrics)
                .flat_map(|s| &s.metrics)
                .filter(|m| m.name == name)
            {
                match &metric.data {
                    Some(metric::Data::Sum(sum)) => {
                        for p in &sum.data_points {
                            upsert(ReceivedPoint {
                                attributes: attrs(&p.attributes),
                                value: number(&p.value),
                                count: None,
                                kind: "sum",
                                monotonic: sum.is_monotonic,
                                unit: metric.unit.clone(),
                            });
                        }
                    }
                    Some(metric::Data::Gauge(gauge)) => {
                        for p in &gauge.data_points {
                            upsert(ReceivedPoint {
                                attributes: attrs(&p.attributes),
                                value: number(&p.value),
                                count: None,
                                kind: "gauge",
                                monotonic: false,
                                unit: metric.unit.clone(),
                            });
                        }
                    }
                    Some(metric::Data::Histogram(histogram)) => {
                        for p in &histogram.data_points {
                            upsert(ReceivedPoint {
                                attributes: attrs(&p.attributes),
                                value: p.sum.unwrap_or(f64::NAN),
                                count: Some(p.count),
                                kind: "histogram",
                                monotonic: false,
                                unit: metric.unit.clone(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        latest
    }
}

/// The value of attribute `key` on `span`.
pub fn span_attribute<'a>(span: &'a Span, key: &str) -> Option<&'a any_value::Value> {
    span.attributes
        .iter()
        .find(|kv| kv.key == key)
        .and_then(|kv| kv.value.as_ref())
        .and_then(|v: &AnyValue| v.value.as_ref())
}

/// The string value of attribute `key` on `span`.
pub fn span_string_attribute<'a>(span: &'a Span, key: &str) -> Option<&'a str> {
    match span_attribute(span, key) {
        Some(any_value::Value::StringValue(s)) => Some(s),
        _ => None,
    }
}

/// The integer value of attribute `key` on `span`.
pub fn span_int_attribute(span: &Span, key: &str) -> Option<i64> {
    match span_attribute(span, key) {
        Some(any_value::Value::IntValue(i)) => Some(*i),
        _ => None,
    }
}

/// A per-test log file under `<workspace>/.result/otel-tests/`, printed
/// (path and size only) when the test panics — the repository's test-log
/// convention (AGENTS.md § "Test writing guidelines").
pub struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    /// Create a uniquely named log whose name starts with `prefix`.
    pub fn new(prefix: &str) -> Self {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/otel-tests");
        std::fs::create_dir_all(&root).expect("create test log directory");
        let path = root.join(format!(
            "{prefix}-{}-{}.log",
            std::process::id(),
            crate::span::now_unix_nanos()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { file, path }
    }

    /// Append one debug-formatted record.
    pub fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        use std::io::Write;
        let _ = writeln!(self.file, "{label}: {value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write;
            // Path and size only, per the test-log convention.
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({} bytes)",
                self.path.display(),
                self.file.metadata().map(|m| m.len()).unwrap_or(0)
            );
        }
    }
}

/// One request an [`OtlpGrpcReceiver`] accepted: its metadata (lower-case
/// names, ASCII values) and its message.
#[derive(Debug, Clone)]
pub struct GrpcReceived<T> {
    /// Request metadata (`authorization`, `x-honeycomb-team`, …).
    pub metadata: std::collections::BTreeMap<String, String>,
    /// The decoded request.
    pub message: T,
}

#[derive(Default)]
struct GrpcState {
    traces: Vec<GrpcReceived<ExportTraceServiceRequest>>,
    metrics: Vec<GrpcReceived<ExportMetricsServiceRequest>>,
}

/// A running in-process OTLP/gRPC receiver (the
/// `opentelemetry.proto.collector.{trace,metrics}.v1` services). Why a
/// stand-in: as for [`OtlpHttpReceiver`] — the tests assert on the exact
/// metadata and messages the exporter sends, offline.
#[derive(Clone)]
pub struct OtlpGrpcReceiver {
    endpoint: String,
    state: Arc<Mutex<GrpcState>>,
}

fn grpc_metadata(
    metadata: &tonic::metadata::MetadataMap,
) -> std::collections::BTreeMap<String, String> {
    metadata
        .iter()
        .filter_map(|entry| match entry {
            tonic::metadata::KeyAndValueRef::Ascii(key, value) => {
                Some((key.as_str().to_string(), value.to_str().ok()?.to_string()))
            }
            tonic::metadata::KeyAndValueRef::Binary(..) => None,
        })
        .collect()
}

#[tonic::async_trait]
impl opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceService
    for OtlpGrpcReceiver
{
    async fn export(
        &self,
        request: tonic::Request<ExportTraceServiceRequest>,
    ) -> Result<
        tonic::Response<
            opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse,
        >,
        tonic::Status,
    > {
        let metadata = grpc_metadata(request.metadata());
        self.state.lock().unwrap().traces.push(GrpcReceived {
            metadata,
            message: request.into_inner(),
        });
        Ok(tonic::Response::new(Default::default()))
    }
}

#[tonic::async_trait]
impl opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::MetricsService
    for OtlpGrpcReceiver
{
    async fn export(
        &self,
        request: tonic::Request<ExportMetricsServiceRequest>,
    ) -> Result<
        tonic::Response<
            opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceResponse,
        >,
        tonic::Status,
    > {
        let metadata = grpc_metadata(request.metadata());
        self.state.lock().unwrap().metrics.push(GrpcReceived {
            metadata,
            message: request.into_inner(),
        });
        Ok(tonic::Response::new(Default::default()))
    }
}

impl OtlpGrpcReceiver {
    /// Bind `127.0.0.1:0` and serve until the runtime ends.
    pub async fn start() -> Self {
        use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::MetricsServiceServer;
        use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::TraceServiceServer;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind receiver");
        let address = listener.local_addr().expect("receiver address");
        let receiver = Self {
            endpoint: format!("http://{address}"),
            state: Arc::new(Mutex::new(GrpcState::default())),
        };
        let service = receiver.clone();
        tokio::spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(TraceServiceServer::new(service.clone()))
                .add_service(MetricsServiceServer::new(service))
                .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
                .await;
        });
        receiver
    }

    /// The base URL to configure as the exporter's `endpoint`.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Every trace export request received.
    pub fn trace_requests(&self) -> Vec<GrpcReceived<ExportTraceServiceRequest>> {
        self.state.lock().unwrap().traces.clone()
    }

    /// Every metrics export request received.
    pub fn metrics_requests(&self) -> Vec<GrpcReceived<ExportMetricsServiceRequest>> {
        self.state.lock().unwrap().metrics.clone()
    }

    /// Every span received.
    pub fn spans(&self) -> Vec<Span> {
        self.trace_requests()
            .into_iter()
            .flat_map(|r| r.message.resource_spans)
            .flat_map(|rs| rs.scope_spans)
            .flat_map(|ss| ss.spans)
            .collect()
    }
}

/// Every exemplar on any data point of metric `name` across `requests`.
pub fn exemplars_of(
    requests: &[ExportMetricsServiceRequest],
    name: &str,
) -> Vec<opentelemetry_proto::tonic::metrics::v1::Exemplar> {
    use opentelemetry_proto::tonic::metrics::v1::metric;
    requests
        .iter()
        .flat_map(|r| &r.resource_metrics)
        .flat_map(|r| &r.scope_metrics)
        .flat_map(|s| &s.metrics)
        .filter(|m| m.name == name)
        .flat_map(|m| match &m.data {
            Some(metric::Data::Sum(sum)) => {
                sum.data_points.iter().flat_map(|p| p.exemplars.clone()).collect::<Vec<_>>()
            }
            Some(metric::Data::Gauge(gauge)) => {
                gauge.data_points.iter().flat_map(|p| p.exemplars.clone()).collect()
            }
            Some(metric::Data::Histogram(histogram)) => {
                histogram.data_points.iter().flat_map(|p| p.exemplars.clone()).collect()
            }
            _ => Vec::new(),
        })
        .collect()
}
