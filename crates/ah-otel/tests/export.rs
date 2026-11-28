// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of the OTLP export pipeline over real sockets.
//!
//! Mocks, and why: the collectors are in-process stand-ins — the
//! `test_support::OtlpHttpReceiver` and a tonic `TraceService`/`MetricsService`
//! implementation — because the assertions are about the exact requests the
//! exporter sends (bodies, headers, metric data points), and no network or
//! vendor account is available to tests. Both speak the real OTLP wire
//! contract using the official `opentelemetry-proto` messages; nothing in the
//! exporter is stubbed.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_config_types::telemetry::{OtelConfig, OtelProtocol};
use ah_otel::test_support::{OtlpHttpReceiver, TestLog, span_string_attribute};
use ah_otel::{
    ContentPolicy, DropReason, ExportPipeline, ExporterSettings, Instrument, InstrumentKind,
    Signal, SpanKind, SpanRecord, TelemetryEmitter, TelemetryShield, ValueType,
};
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::{
    MetricsService, MetricsServiceServer,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{
    TraceService, TraceServiceServer,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::any_value;
use opentelemetry_proto::tonic::metrics::v1::metric;

fn config(endpoint: &str, protocol: &str) -> OtelConfig {
    let mut headers_env = BTreeMap::new();
    headers_env.insert(
        "x-collector-key".to_string(),
        "AH_OTEL_TEST_KEY".to_string(),
    );
    let text = format!(
        "enabled = true\nendpoint = \"{endpoint}\"\nprotocol = \"{protocol}\"\n\
         environment = \"ci\"\nscheduled_delay_ms = 50\nexport_timeout_ms = 2000"
    );
    let mut config: OtelConfig = toml::from_str(&text).unwrap();
    config.headers_env = headers_env;
    config
}

fn env(name: &str) -> Option<String> {
    (name == "AH_OTEL_TEST_KEY").then(|| "collector-secret-key".to_string())
}

fn emitter(settings: ExporterSettings) -> TelemetryEmitter {
    TelemetryEmitter::new(
        ExportPipeline::start(settings).unwrap(),
        TelemetryShield::without_session_secrets(),
        ContentPolicy::default(),
    )
    .with_common_attribute("ah.session_id", "s-1")
}

#[tokio::test]
async fn otlp_http_export_carries_resource_headers_and_parentage() {
    let mut log = TestLog::new("otlp-http-export");
    let receiver = OtlpHttpReceiver::start().await;
    let settings =
        ExporterSettings::from_config(&config(receiver.endpoint(), "otlp-http"), env).unwrap();
    log.record("settings", &settings);
    let emitter = emitter(settings);

    let root = SpanRecord::root("ah.campaign", SpanKind::Internal);
    let child = SpanRecord::child_of(&root.context, "ah.session", SpanKind::Internal);
    let root_ctx = root.context.clone();
    emitter.emit(root);
    emitter.emit(child);
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);

    let spans = receiver.spans();
    log.record("spans", &spans);
    assert_eq!(spans.len(), 2);
    let session = spans.iter().find(|s| s.name == "ah.session").unwrap();
    assert_eq!(session.trace_id, root_ctx.trace_id.to_bytes().to_vec());
    assert_eq!(session.parent_span_id, root_ctx.span_id.to_bytes().to_vec());
    assert_eq!(span_string_attribute(session, "ah.session_id"), Some("s-1"));
    let headers = receiver.trace_request_headers();
    assert_eq!(headers[0]["x-collector-key"], "collector-secret-key");
    assert_eq!(headers[0]["content-type"], "application/x-protobuf");
    assert_eq!(emitter.pipeline().stats().exported_spans, 2);
}

#[tokio::test]
async fn missing_header_env_is_a_named_error() {
    let error = ExporterSettings::from_config(&config("http://127.0.0.1:1", "otlp-http"), |_| None)
        .unwrap_err();
    assert!(error.to_string().contains("AH_OTEL_TEST_KEY"), "{error}");
}

#[tokio::test]
async fn upstream_errors_are_counted_exported_as_a_metric_and_recovered_from() {
    let mut log = TestLog::new("otlp-upstream-error");
    let receiver = OtlpHttpReceiver::start().await;
    let settings =
        ExporterSettings::from_config(&config(receiver.endpoint(), "otlp-http"), env).unwrap();
    let emitter = emitter(settings);

    receiver.fail_with(Some(axum::http::StatusCode::SERVICE_UNAVAILABLE));
    for i in 0..3 {
        emitter.emit(SpanRecord::root(format!("lost-{i}"), SpanKind::Internal));
    }
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);
    let stats = emitter.pipeline().stats();
    log.record("stats after failure", &stats);
    assert_eq!(
        stats.dropped.get(&(Signal::Spans, DropReason::UpstreamError)),
        Some(&3)
    );

    // The collector recovers: later spans and the drop counter go through
    // without restarting anything.
    receiver.fail_with(None);
    emitter.emit(SpanRecord::root("kept", SpanKind::Internal));
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);
    let spans = receiver.spans();
    log.record("spans", &spans);
    assert_eq!(
        spans.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["kept"]
    );

    let metrics = receiver.metrics_requests();
    log.record("metrics", &metrics);
    let sum = metrics
        .iter()
        .flat_map(|r| &r.resource_metrics)
        .flat_map(|r| &r.scope_metrics)
        .flat_map(|s| &s.metrics)
        .rfind(|m| m.name == ah_otel::pipeline::DROPPED_ITEMS_METRIC)
        .expect("dropped_items metric exported");
    let Some(metric::Data::Sum(sum)) = &sum.data else {
        panic!("dropped_items is a Sum")
    };
    assert!(sum.is_monotonic);
    let point = &sum.data_points[0];
    let attr = |key: &str| {
        point.attributes.iter().find(|kv| kv.key == key).and_then(|kv| {
            match kv.value.as_ref()?.value.as_ref()? {
                any_value::Value::StringValue(s) => Some(s.as_str()),
                _ => None,
            }
        })
    };
    assert_eq!(attr("ah.otel.signal"), Some("spans"));
    assert_eq!(attr("ah.otel.reason"), Some("upstream_error"));
}

/// One received trace export and its `x-collector-key` metadata.
type ReceivedTrace = (ExportTraceServiceRequest, Option<String>);

#[derive(Default, Clone)]
struct GrpcCollector {
    traces: Arc<Mutex<Vec<ReceivedTrace>>>,
    metrics: Arc<Mutex<Vec<ExportMetricsServiceRequest>>>,
}

#[tonic::async_trait]
impl TraceService for GrpcCollector {
    async fn export(
        &self,
        request: tonic::Request<ExportTraceServiceRequest>,
    ) -> Result<tonic::Response<ExportTraceServiceResponse>, tonic::Status> {
        let key = request
            .metadata()
            .get("x-collector-key")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        self.traces.lock().unwrap().push((request.into_inner(), key));
        Ok(tonic::Response::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl MetricsService for GrpcCollector {
    async fn export(
        &self,
        request: tonic::Request<ExportMetricsServiceRequest>,
    ) -> Result<tonic::Response<ExportMetricsServiceResponse>, tonic::Status> {
        self.metrics.lock().unwrap().push(request.into_inner());
        Ok(tonic::Response::new(ExportMetricsServiceResponse::default()))
    }
}

const RECOVERIES: Instrument = Instrument {
    name: "test.recoveries",
    description: "recoveries",
    unit: "{recovery}",
    kind: InstrumentKind::Counter,
    value_type: ValueType::Int,
};
const UTILIZATION: Instrument = Instrument {
    name: "test.utilization",
    description: "utilization",
    unit: "1",
    kind: InstrumentKind::Gauge,
    value_type: ValueType::Double,
};
const TOKENS: Instrument = Instrument {
    name: "test.tokens",
    description: "tokens",
    unit: "{token}",
    kind: InstrumentKind::Histogram {
        bounds: &[10.0, 100.0],
    },
    value_type: ValueType::Double,
};

fn record_sample_metrics(emitter: &TelemetryEmitter) {
    let source = |s: &str| vec![ah_otel::Attribute::new("source", s)];
    emitter.record_metric(&RECOVERIES, 1.0, source("a"));
    emitter.record_metric(&RECOVERIES, 2.0, source("a"));
    emitter.record_metric(&RECOVERIES, 1.0, source("b"));
    emitter.record_metric(&UTILIZATION, 0.5, Vec::new());
    emitter.record_metric(&TOKENS, 42.0, Vec::new());
    // Credentials in a metric attribute are scrubbed like span strings, and
    // content attributes never reach a metric.
    emitter.record_metric(
        &RECOVERIES,
        1.0,
        vec![
            ah_otel::Attribute::new("source", "https://bot:hunter2hunter2@git.example/x"),
            ah_otel::Attribute::new(ah_otel::shield::ATTR_COMMAND_ARGS, "rm -rf /"),
        ],
    );
}

#[tokio::test]
async fn otlp_http_metrics_export_cumulative_points_and_survive_a_failed_export() {
    let mut log = TestLog::new("otlp-http-metrics");
    let receiver = OtlpHttpReceiver::start().await;
    let settings =
        ExporterSettings::from_config(&config(receiver.endpoint(), "otlp-http"), env).unwrap();
    let emitter = emitter(settings);

    record_sample_metrics(&emitter);
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);
    let points = receiver.latest_points("test.recoveries");
    log.record("recoveries", &points);
    let value_of = |points: &[ah_otel::test_support::ReceivedPoint], source: &str| {
        points
            .iter()
            .find(|p| p.attributes.get("source").map(String::as_str) == Some(source))
            .map(|p| p.value)
    };
    assert_eq!(value_of(&points, "a"), Some(3.0));
    assert_eq!(value_of(&points, "b"), Some(1.0));
    assert_eq!(
        value_of(&points, "https://[REDACTED]@git.example/x"),
        Some(1.0)
    );
    assert!(points.iter().all(|p| p.kind == "sum" && p.monotonic && p.unit == "{recovery}"));
    assert!(
        points
            .iter()
            .all(|p| !p.attributes.contains_key(ah_otel::shield::ATTR_COMMAND_ARGS))
    );
    let bodies = receiver.raw_metric_bodies().concat();
    assert!(!bodies.windows(8).any(|w| w == b"hunter2h"));
    assert_eq!(receiver.latest_points("test.utilization")[0].value, 0.5);
    let tokens = &receiver.latest_points("test.tokens")[0];
    assert_eq!(
        (tokens.kind, tokens.count, tokens.value),
        ("histogram", Some(1), 42.0)
    );
    // The common span attribute is not stamped on metric points.
    assert!(points.iter().all(|p| !p.attributes.contains_key("ah.session_id")));

    // A refused export drops (and counts) its points; the series stay
    // pending, so the next accepted export carries the cumulative total.
    receiver.fail_with(Some(axum::http::StatusCode::SERVICE_UNAVAILABLE));
    emitter.record_metric(
        &RECOVERIES,
        4.0,
        vec![ah_otel::Attribute::new("source", "a")],
    );
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);
    let stats = emitter.pipeline().stats();
    log.record("stats after failure", &stats);
    // One point of the refused instrument export, and the refused export of
    // the drop counter itself (which that drop changed).
    assert_eq!(
        stats.dropped.get(&(Signal::Metrics, DropReason::UpstreamError)),
        Some(&2)
    );
    receiver.fail_with(None);
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);
    assert_eq!(
        value_of(&receiver.latest_points("test.recoveries"), "a"),
        Some(7.0)
    );
}

const PRODUCER_GAUGE: Instrument = Instrument {
    name: "test.producer.gauge",
    description: "a producer's gauge",
    unit: "{item}",
    kind: InstrumentKind::Gauge,
    value_type: ValueType::Int,
};

/// VAM-M2 (`specs/VCS-Activity-Metrics.md` § "Cardinality" and § "Grafana
/// recipes"): the daemon's resource names its stable instance, a producer's
/// series budget is its own (the shared `max_queue_size` neither caps it nor
/// is taken by it), and a retired series is sent once more, then no longer.
#[tokio::test]
async fn otlp_instance_id_series_budgets_and_retirement() {
    let mut log = TestLog::new("otlp-instance-budget-retire");
    let receiver = OtlpHttpReceiver::start().await;
    let mut settings =
        ExporterSettings::from_config(&config(receiver.endpoint(), "otlp-http"), env).unwrap();
    settings.max_queue_size = 2;
    let pipeline =
        ExportPipeline::start_with_instance_id(settings, Some("daemon-0123".into())).unwrap();
    assert_eq!(pipeline.service_instance_id(), Some("daemon-0123"));
    let shared = TelemetryEmitter::new(
        Arc::clone(&pipeline),
        TelemetryShield::without_session_secrets(),
        ContentPolicy::default(),
    );
    let producer = shared.clone().with_series_budget("test-producer", 5);
    let at = |v: &str| vec![ah_otel::Attribute::new("s", v)];
    for v in ["a", "b", "c"] {
        shared.record_metric(&UTILIZATION, 0.5, at(v));
    }
    for v in ["1", "2", "3", "4", "5", "6"] {
        producer.record_metric(&PRODUCER_GAUGE, 7.0, at(v));
    }
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    let stats = pipeline.stats();
    log.record("stats", &stats);
    // Two of the shared metric's three series (its limit), five of the
    // producer's six (its own), and each drop counted.
    assert_eq!(receiver.latest_points("test.utilization").len(), 2);
    assert_eq!(receiver.latest_points("test.producer.gauge").len(), 5);
    assert_eq!(stats.budget_series.get("test-producer"), Some(&5));
    assert_eq!(
        stats.dropped.get(&(Signal::Metrics, DropReason::QueueFull)),
        Some(&2)
    );
    let resource_ids: Vec<Option<String>> = receiver
        .metrics_requests()
        .iter()
        .flat_map(|request| &request.resource_metrics)
        .map(|resource| {
            resource.resource.as_ref().and_then(|resource| {
                resource.attributes.iter().find(|kv| kv.key == "service.instance.id").and_then(
                    |kv| match kv.value.as_ref().and_then(|v| v.value.as_ref()) {
                        Some(any_value::Value::StringValue(id)) => Some(id.clone()),
                        _ => None,
                    },
                )
            })
        })
        .collect();
    assert!(!resource_ids.is_empty());
    assert!(resource_ids.iter().all(|id| id.as_deref() == Some("daemon-0123")));

    // Retire one: recorded at 0, sent once more, then gone; its place is
    // free for another series.
    producer.record_metric(&PRODUCER_GAUGE, 0.0, at("1"));
    assert!(producer.retire_metric(&PRODUCER_GAUGE, at("1")));
    producer.record_metric(&PRODUCER_GAUGE, 9.0, at("6"));
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    let mark = receiver.metrics_requests().len();
    let points = receiver.latest_points("test.producer.gauge");
    let one = points.iter().find(|p| p.attributes["s"] == "1").expect("sent once more");
    assert_eq!(one.value, 0.0);
    assert_eq!(
        pipeline.stats().budget_series.get("test-producer"),
        Some(&5)
    );
    // Recording every live series again sends no retired one.
    for v in ["2", "3", "4", "5", "6"] {
        producer.record_metric(&PRODUCER_GAUGE, 7.0, at(v));
    }
    assert!(pipeline.flush(Duration::from_secs(10)).await);
    let later: Vec<String> = receiver.metrics_requests()[mark..]
        .iter()
        .flat_map(|request| &request.resource_metrics)
        .flat_map(|r| &r.scope_metrics)
        .flat_map(|s| &s.metrics)
        .filter(|m| m.name == "test.producer.gauge")
        .flat_map(|m| match &m.data {
            Some(metric::Data::Gauge(gauge)) => gauge.data_points.clone(),
            _ => Vec::new(),
        })
        .flat_map(|p| p.attributes)
        .filter_map(|kv| match kv.value.and_then(|v| v.value) {
            Some(any_value::Value::StringValue(v)) => Some(v),
            _ => None,
        })
        .collect();
    log.record("after retirement", &later);
    assert_eq!(later.len(), 5, "{later:?}");
    assert!(!later.contains(&"1".to_string()), "{later:?}");
}

#[tokio::test]
async fn otlp_grpc_export_round_trip() {
    let mut log = TestLog::new("otlp-grpc-export");
    let collector = GrpcCollector::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = collector.clone();
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(TraceServiceServer::new(service.clone()))
            .add_service(MetricsServiceServer::new(service))
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
            .unwrap();
    });
    let settings =
        ExporterSettings::from_config(&config(&format!("http://{address}"), "otlp-grpc"), env)
            .unwrap();
    assert_eq!(settings.protocol, OtelProtocol::OtlpGrpc);
    let emitter = emitter(settings);
    emitter.emit(SpanRecord::root("grpc-span", SpanKind::Client));
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);
    let traces = collector.traces.lock().unwrap().clone();
    log.record("traces", &traces);
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].1.as_deref(), Some("collector-secret-key"));
    let span = &traces[0].0.resource_spans[0].scope_spans[0].spans[0];
    assert_eq!(span.name, "grpc-span");

    // Metrics take the same transport.
    record_sample_metrics(&emitter);
    assert!(emitter.pipeline().flush(Duration::from_secs(10)).await);
    let metrics = collector.metrics.lock().unwrap().clone();
    log.record("metrics", &metrics);
    let names: Vec<_> = metrics
        .iter()
        .flat_map(|r| &r.resource_metrics)
        .flat_map(|r| &r.scope_metrics)
        .flat_map(|s| &s.metrics)
        .map(|m| m.name.as_str())
        .collect();
    for name in ["test.recoveries", "test.utilization", "test.tokens"] {
        assert!(names.contains(&name), "{name} missing from {names:?}");
    }
    assert!(emitter.pipeline().stats().exported_metric_points >= 5);
}
