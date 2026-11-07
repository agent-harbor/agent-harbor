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
        async fn metrics(State(state): State<Arc<Mutex<Received>>>, body: Bytes) -> StatusCode {
            let mut state = state.lock().unwrap();
            if let Some(status) = state.fail_with {
                return status;
            }
            state.metrics.push(body.to_vec());
            StatusCode::OK
        }
        let app = Router::new()
            .route("/v1/traces", post(traces))
            .route("/v1/metrics", post(metrics))
            .with_state(Arc::clone(&state));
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
