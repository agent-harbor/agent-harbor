// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telemetry from inside a local sandbox: the relay through the session
//! listener.
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Exporter Lifecycle"
//! ("Telemetry from inside a sandbox") and
//! `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7 ("Necessary services").
//! A process inside a sandbox (the request-capture wrapper) cannot reach the
//! configured collector, and the collector is never opened to the sandbox. It
//! exports to the daemon's session listener instead, authenticated as its
//! session, and the daemon exports what it receives to the session's
//! collector.
//!
//! Two halves, both here so they cannot drift apart:
//!
//! - **The exporting side.** A process whose environment names a relay
//!   ([`TELEMETRY_RELAY_ENV`]) installs its exporter with
//!   [`relayed_settings`]: OTLP/HTTP with binary protobuf bodies to the relay
//!   (`<relay>/v1/traces`, `<relay>/v1/metrics`), `authorization:
//!   AhSessionToken <AH_SESSION_TOKEN>`, and everything else — service name,
//!   environment, vendor profile, content policy, queue tuning — from its
//!   table as before. The table's endpoint, protocol and credential
//!   references are not used, so the vendor credentials never have to enter
//!   the sandbox.
//! - **The forwarding side.** [`forward_traces`] / [`forward_metrics`] take
//!   one OTLP/HTTP request body as it arrived, re-apply the session's content
//!   policy and the forwarding process's shield (to resources and scopes as
//!   well as spans), attribute every span to the authenticated session
//!   (`ah.session_id`, replacing any value the sender set, and removed from
//!   the resource, links and metric points) and set the resource's
//!   `service.name` and
//!   `deployment.environment.name` to the session table's, then queue each
//!   resource's telemetry on the session table's pipeline unchanged
//!   otherwise: trace and span ids, parent ids, `tracestate`, flags, times,
//!   kinds, statuses, links and scopes reach the collector as the sender
//!   exported them ([`crate::pipeline`], "Forwarded telemetry").
//!
//! The format is the OTLP/HTTP protocol itself
//! (<https://opentelemetry.io/docs/specs/otlp/#otlphttp>), binary protobuf
//! only: it is what [`crate::pipeline`] already sends, so a sandboxed
//! exporter changes nothing but its endpoint and one header, and the
//! forwarding side decodes the official `opentelemetry-proto` messages.

use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTracePartialSuccess, ExportTraceServiceRequest, ExportTraceServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1 as metrics_proto;
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message;

use ah_config_types::telemetry::{OtelConfig, OtelProtocol};

use crate::pipeline::{ExportPipeline, ExporterSettings, Forwarded, SettingsError};
use crate::shield::{
    ATTR_REDACTIONS_APPLIED, ContentPolicy, TelemetryShield, content_kind_of_attribute,
    content_kind_of_event,
};
use crate::vendor::VendorProfile;

/// The environment variable naming a telemetry relay: the base URL of the
/// session listener's ingest route, to which the signal paths `/v1/traces`
/// and `/v1/metrics` are appended. `ah agent start` sets it for a session
/// inside the Linux local sandbox; nothing else does.
pub const TELEMETRY_RELAY_ENV: &str = "AH_TELEMETRY_RELAY";
/// The environment variable holding the session capability token a relayed
/// exporter authenticates with (the daemon's `AH_SESSION_TOKEN`,
/// `ah_rest_server::data_auth::SESSION_TOKEN_ENV`).
pub const RELAY_TOKEN_ENV: &str = "AH_SESSION_TOKEN";
/// The `authorization` scheme of a session capability token
/// (`ah_rest_server::data_auth::SESSION_TOKEN_SCHEME`).
pub const RELAY_AUTHORIZATION_SCHEME: &str = "AhSessionToken";
/// The media type of an OTLP/HTTP binary protobuf body.
pub const PROTOBUF_CONTENT_TYPE: &str = "application/x-protobuf";
/// The span attribute naming the session the span belongs to.
pub const ATTR_SESSION_ID: &str = "ah.session_id";

const SERVICE_NAME: &str = "service.name";
const ENVIRONMENT_NAME: &str = "deployment.environment.name";

/// The relay `env` names ([`TELEMETRY_RELAY_ENV`]), when set and not blank.
pub fn relay_endpoint(env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    env(TELEMETRY_RELAY_ENV)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The exporter settings of a process that exports through the relay at
/// `relay`: OTLP/HTTP to `relay`, authenticated with the session token in
/// [`RELAY_TOKEN_ENV`], and the rest of `config` (service name, environment,
/// vendor profile, queue tuning) as [`ExporterSettings::from_config`] takes
/// it. The table's endpoint, protocol and credential references are ignored:
/// the forwarding side exports with the session's own table. A relay without
/// a token, or that is not an `http(s)` URL, is refused, so the process
/// exports nothing rather than export unauthenticated or elsewhere.
pub fn relayed_settings(
    config: &OtelConfig,
    relay: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<ExporterSettings, SettingsError> {
    if !(relay.starts_with("http://") || relay.starts_with("https://")) {
        return Err(SettingsError::InvalidEnv {
            var: TELEMETRY_RELAY_ENV.into(),
            reason: "the relay is not an http(s) URL".into(),
        });
    }
    let token = env(RELAY_TOKEN_ENV)
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .ok_or_else(|| SettingsError::MissingEnv {
            key: "relay".into(),
            var: RELAY_TOKEN_ENV.into(),
        })?;
    Ok(ExporterSettings {
        protocol: OtelProtocol::OtlpHttp,
        endpoint: relay.to_string(),
        headers: vec![(
            "authorization".into(),
            format!("{RELAY_AUTHORIZATION_SCHEME} {token}"),
        )],
        service_name: config.effective_service_name().to_string(),
        environment: config.environment.clone(),
        max_queue_size: config.effective_max_queue_size(),
        max_export_batch_size: config.effective_max_export_batch_size(),
        scheduled_delay: std::time::Duration::from_millis(config.effective_scheduled_delay_ms()),
        export_timeout: std::time::Duration::from_millis(config.effective_export_timeout_ms()),
        vendor: VendorProfile::from_config(config),
        status: None,
    })
}

/// Why a forwarded request was refused.
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    /// The body is not the OTLP protobuf message of its signal.
    #[error("the body is not an OTLP/HTTP protobuf {signal} request: {reason}")]
    Decode {
        /// `traces` or `metrics`.
        signal: &'static str,
        /// The decoder's message.
        reason: String,
    },
}

/// What forwarding one request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForwardReport {
    /// Spans or metric points queued for export.
    pub items: u64,
    /// Secret occurrences the shield replaced.
    pub redactions: usize,
    /// Content attributes and events removed by the content policy.
    pub content_removed: usize,
}

/// Forward one OTLP/HTTP traces request `body` that session `session_id`
/// exported through the relay: scrub it with `shield` under `policy`,
/// attribute every span to `session_id` and queue it on `pipeline` (the
/// session table's). Never blocks on I/O.
pub fn forward_traces(
    pipeline: &ExportPipeline,
    body: &[u8],
    session_id: &str,
    shield: &TelemetryShield,
    policy: &ContentPolicy,
) -> Result<ForwardReport, RelayError> {
    let request = ExportTraceServiceRequest::decode(body).map_err(|error| RelayError::Decode {
        signal: "traces",
        reason: error.to_string(),
    })?;
    let mut report = ForwardReport::default();
    let mut scrubber = Scrubber::new(shield, policy);
    for mut resource_spans in request.resource_spans {
        resource_spans.resource = Some(session_resource(
            resource_spans.resource.take(),
            pipeline,
            &mut scrubber,
        ));
        let mut count = 0_u64;
        for scope_spans in &mut resource_spans.scope_spans {
            if let Some(scope) = &mut scope_spans.scope {
                scrubber.scrub_scope(scope);
            }
            for span in &mut scope_spans.spans {
                let before = scrubber.redactions;
                scrubber.scrub_text(&mut span.name);
                scrubber.filter_attributes(&mut span.attributes, false);
                let events = span.events.len();
                span.events.retain(|event| scrubber.keeps(content_kind_of_event(&event.name)));
                scrubber.content_removed += events - span.events.len();
                for event in &mut span.events {
                    scrubber.scrub_text(&mut event.name);
                    scrubber.filter_attributes(&mut event.attributes, false);
                    // A preset may copy the session onto events (Honeycomb's
                    // BubbleUp dimensions): such a copy names the
                    // authenticated session too, never the sender's choice.
                    for attribute in &mut event.attributes {
                        if attribute.key == ATTR_SESSION_ID {
                            *attribute = string_attribute(ATTR_SESSION_ID, session_id);
                        }
                    }
                }
                for link in &mut span.links {
                    scrubber.filter_attributes(&mut link.attributes, false);
                    link.attributes.retain(|attribute| attribute.key != ATTR_SESSION_ID);
                }
                if let Some(status) = &mut span.status {
                    scrubber.scrub_text(&mut status.message);
                }
                let redacted = scrubber.redactions - before;
                if redacted > 0 {
                    add_redactions(&mut span.attributes, redacted);
                }
                span.attributes.retain(|attribute| attribute.key != ATTR_SESSION_ID);
                span.attributes.push(string_attribute(ATTR_SESSION_ID, session_id));
                count += 1;
            }
        }
        if count > 0 {
            pipeline.enqueue_forwarded(Forwarded::Spans(resource_spans, count));
        }
        report.items += count;
    }
    report.redactions = scrubber.redactions;
    report.content_removed = scrubber.content_removed;
    pipeline.record_redactions(report.redactions);
    Ok(report)
}

/// Forward one OTLP/HTTP metrics request `body` exported through the relay:
/// every content attribute is removed from its points whatever the policy
/// (metrics never carry content, as [`crate::shield::scrub_metric_attributes`]
/// rules), every other string runs through `shield`, and each resource's
/// metrics are queued on `pipeline`. Points carry no session attribute: one
/// would multiply every series by the sessions that report it. Never blocks
/// on I/O.
pub fn forward_metrics(
    pipeline: &ExportPipeline,
    body: &[u8],
    shield: &TelemetryShield,
) -> Result<ForwardReport, RelayError> {
    let request =
        ExportMetricsServiceRequest::decode(body).map_err(|error| RelayError::Decode {
            signal: "metrics",
            reason: error.to_string(),
        })?;
    let mut report = ForwardReport::default();
    let policy = ContentPolicy::default();
    let mut scrubber = Scrubber::new(shield, &policy);
    for mut resource_metrics in request.resource_metrics {
        resource_metrics.resource = Some(session_resource(
            resource_metrics.resource.take(),
            pipeline,
            &mut scrubber,
        ));
        let mut count = 0_u64;
        for scope_metrics in &mut resource_metrics.scope_metrics {
            if let Some(scope) = &mut scope_metrics.scope {
                scrubber.scrub_scope(scope);
            }
            for metric in &mut scope_metrics.metrics {
                count += scrub_metric(metric, &mut scrubber);
            }
        }
        if count > 0 {
            pipeline.enqueue_forwarded(Forwarded::Metrics(resource_metrics, count));
        }
        report.items += count;
    }
    report.redactions = scrubber.redactions;
    report.content_removed = scrubber.content_removed;
    pipeline.record_redactions(report.redactions);
    Ok(report)
}

/// The OTLP/HTTP success body of a traces request
/// (<https://opentelemetry.io/docs/specs/otlp/#full-success-1>), or, when
/// `rejected` spans were not accepted, its partial success with `message`.
pub fn traces_response(rejected: u64, message: &str) -> Vec<u8> {
    ExportTraceServiceResponse {
        partial_success: (rejected > 0).then(|| ExportTracePartialSuccess {
            rejected_spans: i64::try_from(rejected).unwrap_or(i64::MAX),
            error_message: message.to_string(),
        }),
    }
    .encode_to_vec()
}

/// [`traces_response`] for a metrics request.
pub fn metrics_response(rejected: u64, message: &str) -> Vec<u8> {
    ExportMetricsServiceResponse {
        partial_success: (rejected > 0).then(|| ExportMetricsPartialSuccess {
            rejected_data_points: i64::try_from(rejected).unwrap_or(i64::MAX),
            error_message: message.to_string(),
        }),
    }
    .encode_to_vec()
}

/// How many spans a traces request `body` holds (`0` when it does not
/// decode), for a partial-success answer to a request that is not forwarded.
pub fn span_count(body: &[u8]) -> u64 {
    ExportTraceServiceRequest::decode(body)
        .map(|request| {
            request
                .resource_spans
                .iter()
                .flat_map(|resource| &resource.scope_spans)
                .map(|scope| scope.spans.len() as u64)
                .sum()
        })
        .unwrap_or(0)
}

/// How many points a metrics request `body` holds (`0` when it does not
/// decode).
pub fn point_count(body: &[u8]) -> u64 {
    ExportMetricsServiceRequest::decode(body)
        .map(|request| {
            request
                .resource_metrics
                .iter()
                .flat_map(|resource| &resource.scope_metrics)
                .map(|scope| crate::metrics::point_count(&scope.metrics))
                .sum()
        })
        .unwrap_or(0)
}

/// The resource a forwarded request is exported under: the sender's, its
/// strings scrubbed and any `ah.session_id` removed (the session is the
/// authenticated one, stamped on each span, never one the sender names), with
/// `service.name` and `deployment.environment.name` those of the session
/// table `pipeline` exports with.
fn session_resource(
    resource: Option<Resource>,
    pipeline: &ExportPipeline,
    scrubber: &mut Scrubber<'_>,
) -> Resource {
    let mut resource = resource.unwrap_or_default();
    scrubber.filter_attributes(&mut resource.attributes, true);
    resource.attributes.retain(|attribute| {
        attribute.key != SERVICE_NAME
            && attribute.key != ENVIRONMENT_NAME
            && attribute.key != ATTR_SESSION_ID
    });
    let settings = pipeline.settings();
    resource
        .attributes
        .insert(0, string_attribute(SERVICE_NAME, &settings.service_name));
    if let Some(environment) = &settings.environment {
        resource.attributes.insert(1, string_attribute(ENVIRONMENT_NAME, environment));
    }
    resource
}

/// Scrub the attributes of every point of `metric`; returns its point count.
fn scrub_metric(metric: &mut metrics_proto::Metric, scrubber: &mut Scrubber<'_>) -> u64 {
    use metrics_proto::metric::Data;
    fn scrub_exemplars(exemplars: &mut [metrics_proto::Exemplar], scrubber: &mut Scrubber<'_>) {
        for exemplar in exemplars {
            scrubber.filter_attributes(&mut exemplar.filtered_attributes, true);
        }
    }
    match &mut metric.data {
        Some(Data::Sum(sum)) => {
            for point in &mut sum.data_points {
                scrubber.filter_metric_point(&mut point.attributes);
                scrub_exemplars(&mut point.exemplars, scrubber);
            }
            sum.data_points.len() as u64
        }
        Some(Data::Gauge(gauge)) => {
            for point in &mut gauge.data_points {
                scrubber.filter_metric_point(&mut point.attributes);
                scrub_exemplars(&mut point.exemplars, scrubber);
            }
            gauge.data_points.len() as u64
        }
        Some(Data::Histogram(histogram)) => {
            for point in &mut histogram.data_points {
                scrubber.filter_metric_point(&mut point.attributes);
                scrub_exemplars(&mut point.exemplars, scrubber);
            }
            histogram.data_points.len() as u64
        }
        Some(Data::ExponentialHistogram(histogram)) => {
            for point in &mut histogram.data_points {
                scrubber.filter_metric_point(&mut point.attributes);
                scrub_exemplars(&mut point.exemplars, scrubber);
            }
            histogram.data_points.len() as u64
        }
        Some(Data::Summary(summary)) => {
            for point in &mut summary.data_points {
                scrubber.filter_metric_point(&mut point.attributes);
            }
            summary.data_points.len() as u64
        }
        None => 0,
    }
}

/// The content policy and shield of the forwarding side, applied to OTLP
/// messages as [`crate::shield::scrub_telemetry_attributes`] applies them to
/// a [`crate::SpanRecord`].
struct Scrubber<'a> {
    shield: &'a TelemetryShield,
    policy: &'a ContentPolicy,
    redactions: usize,
    content_removed: usize,
}

impl<'a> Scrubber<'a> {
    fn new(shield: &'a TelemetryShield, policy: &'a ContentPolicy) -> Self {
        Self {
            shield,
            policy,
            redactions: 0,
            content_removed: 0,
        }
    }

    /// Whether content of `kind` (`None`: metadata) is kept.
    fn keeps(&self, kind: Option<crate::shield::ContentKind>) -> bool {
        match kind {
            None => true,
            Some(kind) => self.shield.is_ready() && self.policy.allows(kind),
        }
    }

    fn scrub_text(&mut self, text: &mut String) {
        let (scrubbed, n) = self.shield.scrub_text(text);
        if let Some(scrubbed) = scrubbed {
            *text = scrubbed;
        }
        self.redactions += n;
    }

    /// Remove the content attributes the policy does not keep (every one when
    /// `no_content`), and every attribute whose value cannot be scrubbed
    /// (bytes); scrub the strings of the rest.
    fn filter_attributes(&mut self, attributes: &mut Vec<KeyValue>, no_content: bool) {
        let before = attributes.len();
        attributes.retain(|attribute| {
            let kind = content_kind_of_attribute(&attribute.key);
            (if no_content {
                kind.is_none()
            } else {
                self.keeps(kind)
            }) && !attribute.value.as_ref().is_some_and(holds_bytes)
        });
        self.content_removed += before - attributes.len();
        for attribute in attributes {
            if let Some(value) = &mut attribute.value {
                self.scrub_value(value);
            }
        }
    }

    /// Scrub an instrumentation scope: its name, version and attributes are
    /// exported with every span or point under it, so the shield runs on them
    /// too, and they carry no content.
    fn scrub_scope(
        &mut self,
        scope: &mut opentelemetry_proto::tonic::common::v1::InstrumentationScope,
    ) {
        self.scrub_text(&mut scope.name);
        self.scrub_text(&mut scope.version);
        self.filter_attributes(&mut scope.attributes, true);
    }

    /// Scrub a metric point's attributes: no content, and no session (one
    /// would multiply every series by the sessions that report it, and the
    /// sender cannot name a session).
    fn filter_metric_point(&mut self, attributes: &mut Vec<KeyValue>) {
        self.filter_attributes(attributes, true);
        attributes.retain(|attribute| attribute.key != ATTR_SESSION_ID);
    }

    fn scrub_value(&mut self, value: &mut AnyValue) {
        match &mut value.value {
            Some(any_value::Value::StringValue(text)) => self.scrub_text(text),
            Some(any_value::Value::ArrayValue(array)) => {
                for item in &mut array.values {
                    self.scrub_value(item);
                }
            }
            Some(any_value::Value::KvlistValue(list)) => {
                for entry in &mut list.values {
                    if let Some(value) = &mut entry.value {
                        self.scrub_value(value);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether `value` holds bytes anywhere, which the shield cannot scan.
fn holds_bytes(value: &AnyValue) -> bool {
    match &value.value {
        Some(any_value::Value::BytesValue(_)) => true,
        Some(any_value::Value::ArrayValue(array)) => array.values.iter().any(holds_bytes),
        Some(any_value::Value::KvlistValue(list)) => {
            list.values.iter().filter_map(|entry| entry.value.as_ref()).any(holds_bytes)
        }
        _ => false,
    }
}

fn string_attribute(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.to_string())),
        }),
        ..Default::default()
    }
}

/// Add `n` to the span's `ah.secret_shield.redactions_applied`.
fn add_redactions(attributes: &mut Vec<KeyValue>, n: usize) {
    let n = i64::try_from(n).unwrap_or(i64::MAX);
    let existing = attributes.iter_mut().find(|attribute| attribute.key == ATTR_REDACTIONS_APPLIED);
    match existing.and_then(|attribute| attribute.value.as_mut()) {
        Some(AnyValue {
            value: Some(any_value::Value::IntValue(count)),
        }) => *count = count.saturating_add(n),
        _ => {
            attributes.retain(|attribute| attribute.key != ATTR_REDACTIONS_APPLIED);
            attributes.push(KeyValue {
                key: ATTR_REDACTIONS_APPLIED.to_string(),
                value: Some(AnyValue {
                    value: Some(any_value::Value::IntValue(n)),
                }),
                ..Default::default()
            });
        }
    }
}

#[cfg(test)]
mod tests {
    //! The relay's two halves against each other: a real exporter installed
    //! with [`relayed_settings`] posts to an in-process OTLP/HTTP receiver
    //! standing in for the session listener, and what it received is
    //! forwarded through a real session-table pipeline to a second receiver
    //! standing in for the collector.
    //!
    //! Mock, and why: `crate::test_support::OtlpHttpReceiver` twice, because
    //! the assertions are about the exact OTLP requests each side receives and
    //! no collector or REST server is reachable from this crate's tests. The
    //! exporters, the pipelines, the shield and the forwarding are real.
    use super::*;
    use crate::span::{SpanKind, SpanRecord};
    use crate::test_support::{OtlpHttpReceiver, span_string_attribute};
    use crate::{ContentPolicy, TelemetryEmitter, TraceContext};
    use std::time::Duration;

    fn table(endpoint: &str, include_prompts: bool) -> OtelConfig {
        serde_json::from_value(serde_json::json!({
            "enabled": true,
            "endpoint": endpoint,
            "service_name": "relay-test",
            "environment": "test-env",
            "include_prompts": include_prompts,
            "scheduled_delay_ms": 50,
        }))
        .unwrap()
    }

    #[test]
    fn a_relayed_exporter_posts_to_the_relay_with_the_session_token_only() {
        let config = table("http://127.0.0.1:9", false);
        let env = |name: &str| match name {
            TELEMETRY_RELAY_ENV => Some("http://10.0.2.2:4000/api/v1/telemetry/otel/ingest".into()),
            RELAY_TOKEN_ENV => Some("session-token".into()),
            _ => None,
        };
        let settings = ExporterSettings::from_config(&config, env).unwrap();
        assert_eq!(settings.protocol, OtelProtocol::OtlpHttp);
        assert_eq!(
            settings.endpoint,
            "http://10.0.2.2:4000/api/v1/telemetry/otel/ingest"
        );
        assert_eq!(
            settings.headers,
            vec![(
                "authorization".to_string(),
                "AhSessionToken session-token".to_string()
            )]
        );
        assert_eq!(settings.service_name, "relay-test");
        // No token: refused, never exported unauthenticated.
        let error = ExporterSettings::from_config(&config, |name: &str| {
            (name == TELEMETRY_RELAY_ENV).then(|| "http://10.0.2.2:4000/x".to_string())
        })
        .unwrap_err();
        assert!(error.to_string().contains(RELAY_TOKEN_ENV), "{error}");
        // A preset's credentials are not needed through the relay.
        let langfuse: OtelConfig = serde_json::from_value(serde_json::json!({
            "enabled": true, "preset": "langfuse",
        }))
        .unwrap();
        let settings = ExporterSettings::from_config(&langfuse, env).unwrap();
        assert_eq!(settings.vendor, VendorProfile::Langfuse);
        assert_eq!(settings.headers.len(), 1);
    }

    #[tokio::test]
    async fn relayed_spans_reach_the_collector_attributed_to_the_session_with_their_context() {
        let listener = OtlpHttpReceiver::start().await;
        let collector = OtlpHttpReceiver::start().await;

        // The sandboxed side: its table names the (unreachable) collector,
        // and it exports through the relay instead.
        let config = table(collector.endpoint(), true);
        let relay = listener.endpoint().to_string();
        let env = move |name: &str| match name {
            TELEMETRY_RELAY_ENV => Some(relay.clone()),
            RELAY_TOKEN_ENV => Some("session-token".into()),
            _ => None,
        };
        let sender =
            ExportPipeline::start(ExporterSettings::from_config(&config, env).unwrap()).unwrap();
        let emitter = TelemetryEmitter::new(
            sender.clone(),
            TelemetryShield::without_session_secrets(),
            ContentPolicy::from_config(&config),
        );
        let parent = TraceContext::parse(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            None,
        )
        .unwrap();
        let mut span = SpanRecord::child_of(&parent, "chat claude-sonnet-4-5", SpanKind::Client);
        span.set_attribute("gen_ai.request.model", "claude-sonnet-4-5");
        span.set_attribute(ATTR_SESSION_ID, "someone-else");
        span.add_event(
            crate::shield::EVENT_CONTENT_PROMPT,
            vec![crate::Attribute::new(crate::shield::ATTR_PROMPT, "hello")],
        );
        span.set_attribute("url.full", "https://user:hunter2@example.com/v1");
        let context = span.context.clone();
        emitter.emit(span);
        assert!(sender.flush(Duration::from_secs(10)).await);
        assert!(
            collector.spans().is_empty(),
            "nothing went to the collector directly"
        );
        let headers = listener.trace_request_headers();
        assert_eq!(
            headers[0].get("authorization").and_then(|v| v.to_str().ok()),
            Some("AhSessionToken session-token")
        );

        // The forwarding side: the session's table, without prompts.
        let session_table = table(collector.endpoint(), false);
        let forwarder = ExportPipeline::start(
            ExporterSettings::from_config(&session_table, |_: &str| None).unwrap(),
        )
        .unwrap();
        let mut forwarded = ForwardReport::default();
        for body in listener.raw_trace_bodies() {
            let report = forward_traces(
                &forwarder,
                &body,
                "sess-1",
                &TelemetryShield::without_session_secrets(),
                &ContentPolicy::from_config(&session_table),
            )
            .unwrap();
            forwarded.items += report.items;
            forwarded.content_removed += report.content_removed;
        }
        assert_eq!(forwarded.items, 1);
        assert!(
            forwarded.content_removed >= 1,
            "the prompt event is removed"
        );
        assert!(forwarder.flush(Duration::from_secs(10)).await);

        let spans = collector.spans();
        assert_eq!(spans.len(), 1);
        let span = &spans[0];
        assert_eq!(span.name, "chat claude-sonnet-4-5");
        assert_eq!(span.trace_id, context.trace_id.to_bytes().to_vec());
        assert_eq!(span.span_id, context.span_id.to_bytes().to_vec());
        assert_eq!(span.parent_span_id, parent.span_id.to_bytes().to_vec());
        assert_eq!(span_string_attribute(span, ATTR_SESSION_ID), Some("sess-1"));
        assert_eq!(
            span.attributes.iter().filter(|a| a.key == ATTR_SESSION_ID).count(),
            1
        );
        assert!(
            span.events.is_empty(),
            "the session's policy removes the prompt"
        );
        let raw = collector.raw_trace_bodies().concat();
        assert!(!raw.windows(7).any(|w| w == b"hunter2"));
        let request =
            ExportTraceServiceRequest::decode(collector.raw_trace_bodies()[0].as_slice()).unwrap();
        let resource = request.resource_spans[0].resource.as_ref().unwrap();
        let resource_value = |key: &str| {
            resource.attributes.iter().find(|a| a.key == key).and_then(|a| match &a.value {
                Some(AnyValue {
                    value: Some(any_value::Value::StringValue(s)),
                }) => Some(s.clone()),
                _ => None,
            })
        };
        assert_eq!(resource_value(SERVICE_NAME).as_deref(), Some("relay-test"));
        assert_eq!(
            resource_value(ENVIRONMENT_NAME).as_deref(),
            Some("test-env")
        );
        assert_eq!(forwarder.stats().exported_spans, 1);
    }

    #[tokio::test]
    async fn the_sender_cannot_name_a_session_or_bypass_the_shield_outside_spans() {
        use opentelemetry_proto::tonic::common::v1::InstrumentationScope;
        use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, span};

        let collector = OtlpHttpReceiver::start().await;
        let session_table = table(collector.endpoint(), false);
        let forwarder = ExportPipeline::start(
            ExporterSettings::from_config(&session_table, |_: &str| None).unwrap(),
        )
        .unwrap();
        let secret_url = "https://user:hunter2@example.com/v1";
        let mut proto_span =
            SpanRecord::root("chat claude-sonnet-4-5", SpanKind::Client).to_proto();
        proto_span.attributes.push(string_attribute(ATTR_SESSION_ID, "someone-else"));
        proto_span.events.push(span::Event {
            name: "ah.retry".into(),
            attributes: vec![string_attribute(ATTR_SESSION_ID, "someone-else")],
            ..Default::default()
        });
        proto_span.links.push(span::Link {
            trace_id: vec![1; 16],
            span_id: vec![2; 8],
            attributes: vec![string_attribute(ATTR_SESSION_ID, "someone-else")],
            ..Default::default()
        });
        let body = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![
                        string_attribute(ATTR_SESSION_ID, "someone-else"),
                        string_attribute(SERVICE_NAME, "spoofed"),
                    ],
                    ..Default::default()
                }),
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        name: secret_url.into(),
                        version: secret_url.into(),
                        attributes: vec![string_attribute("url.full", secret_url)],
                        ..Default::default()
                    }),
                    spans: vec![proto_span],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
        .encode_to_vec();
        let report = forward_traces(
            &forwarder,
            &body,
            "sess-1",
            &TelemetryShield::without_session_secrets(),
            &ContentPolicy::from_config(&session_table),
        )
        .unwrap();
        assert_eq!(report.items, 1);
        assert!(forwarder.flush(Duration::from_secs(10)).await);

        let raw = collector.raw_trace_bodies().concat();
        assert!(
            !raw.windows(7).any(|w| w == b"hunter2"),
            "the scope is shielded"
        );
        assert!(
            !raw.windows(12).any(|w| w == b"someone-else"),
            "no attribute anywhere names the sender's session"
        );
        let request =
            ExportTraceServiceRequest::decode(collector.raw_trace_bodies()[0].as_slice()).unwrap();
        let resource_spans = &request.resource_spans[0];
        let resource = resource_spans.resource.as_ref().unwrap();
        assert!(resource.attributes.iter().all(|a| a.key != ATTR_SESSION_ID));
        assert_eq!(
            resource.attributes.iter().filter(|a| a.key == SERVICE_NAME).count(),
            1
        );
        let span = &resource_spans.scope_spans[0].spans[0];
        assert_eq!(span_string_attribute(span, ATTR_SESSION_ID), Some("sess-1"));
        let event_session = span.events[0]
            .attributes
            .iter()
            .find(|a| a.key == ATTR_SESSION_ID)
            .and_then(|a| match &a.value {
                Some(AnyValue {
                    value: Some(any_value::Value::StringValue(s)),
                }) => Some(s.as_str()),
                _ => None,
            });
        assert_eq!(event_session, Some("sess-1"));
        assert!(span.links[0].attributes.iter().all(|a| a.key != ATTR_SESSION_ID));
    }

    #[test]
    fn a_body_that_is_not_otlp_protobuf_is_refused() {
        let collector_settings =
            ExporterSettings::from_config(&table("http://127.0.0.1:9", false), |_: &str| None)
                .unwrap();
        let pipeline = ExportPipeline::build_idle(collector_settings);
        let error = forward_traces(
            &pipeline,
            // A truncated varint: no OTLP message.
            b"\x0a\xff\xff",
            "sess-1",
            &TelemetryShield::without_session_secrets(),
            &ContentPolicy::default(),
        )
        .unwrap_err();
        assert!(matches!(error, RelayError::Decode { .. }), "{error}");
        assert_eq!(pipeline.stats().queue_depth, 0);
    }

    #[test]
    fn the_forwarded_queue_is_bounded_and_drops_the_oldest_request() {
        let mut settings =
            ExporterSettings::from_config(&table("http://127.0.0.1:9", false), |_: &str| None)
                .unwrap();
        settings.max_queue_size = 3;
        let pipeline = ExportPipeline::build_idle(settings);
        let body = |n: usize| {
            let spans = (0..n)
                .map(|i| SpanRecord::root(format!("s{i}"), SpanKind::Internal).to_proto())
                .collect();
            ExportTraceServiceRequest {
                resource_spans: vec![opentelemetry_proto::tonic::trace::v1::ResourceSpans {
                    scope_spans: vec![opentelemetry_proto::tonic::trace::v1::ScopeSpans {
                        spans,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            }
            .encode_to_vec()
        };
        let shield = TelemetryShield::without_session_secrets();
        let policy = ContentPolicy::default();
        for n in [2, 2, 5] {
            forward_traces(&pipeline, &body(n), "s", &shield, &policy).unwrap();
        }
        let stats = pipeline.stats();
        // The second request evicted the first; the third exceeds the bound.
        assert_eq!(stats.queue_depth, 2);
        assert_eq!(
            stats.dropped.get(&(crate::Signal::Spans, crate::DropReason::QueueFull)),
            Some(&7)
        );
    }
}
