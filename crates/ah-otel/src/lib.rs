// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry export foundation for Agent Harbor.
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md`. Shared by the task
//! executor, the recorder and `llm-api-proxy` so all three propagate the same
//! W3C trace context and export through the same scrubbed, bounded pipeline:
//!
//! - [`trace_context`]: W3C `traceparent` parsing/formatting
//!   (<https://www.w3.org/TR/trace-context/>), the `AH_TRACEPARENT`
//!   propagation conventions and derived campaign/session identifiers;
//! - [`span`]: the span model and its OTLP encoding;
//! - [`shield`]: the mandatory telemetry scrubber
//!   ([`scrub_telemetry_attributes`]) and fail-closed content suppression;
//! - [`pipeline`]: the non-blocking OTLP/HTTP and OTLP/gRPC exporter with a
//!   bounded drop-oldest queue and the `ah.otel.exporter.dropped_items`
//!   counter;
//! - [`metrics`]: OTLP metric instruments (counters, gauges, histograms)
//!   aggregated cumulatively and exported by the same pipeline;
//! - [`semconv`]: semantic-convention helpers shared by the exporting
//!   components (`gen_ai.system` from a provider host, the token and cost
//!   instruments);
//! - [`vendor`]: the turnkey presets (Langfuse, Datadog, Grafana,
//!   Honeycomb): endpoints, credential headers and attribute mappings;
//! - [`status`]: per-process exporter status files, read by
//!   `ah telemetry status` and `GET /api/v1/telemetry/otel/status`;
//! - [`self_test`]: the canary export self-test of `ah telemetry
//!   test-export` and `POST /api/v1/telemetry/otel/test-export`;
//! - [`relay`]: telemetry from inside a local sandbox, exported through the
//!   daemon's session listener and forwarded to the session's collector;
//! - [`launch`]: the environment a launcher hands the processes it starts
//!   (`AH_TELEMETRY_OTEL`, `AH_TELEMETRY_SESSION`) and per-process exporter
//!   installation;
//! - [`TelemetryEmitter`]: the only way into the queue, scrubbing first.
//!
//! This crate deliberately carries no OpenTelemetry SDK: Agent Harbor's
//! spans come from its own capture paths, and owning the queue is what lets
//! the scrubber sit in front of it and the drop counter carry reasons.

pub mod emitter;
pub mod launch;
pub mod metrics;
pub mod pipeline;
pub mod relay;
pub mod self_test;
pub mod semconv;
pub mod shield;
pub mod span;
pub mod status;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod trace_context;
pub mod vendor;

pub use emitter::TelemetryEmitter;
pub use launch::{
    LAUNCHER_SCOPED_VARIABLES, LaunchSessionAttributes, TELEMETRY_OTEL_ENV, TELEMETRY_SESSION_ENV,
};
pub use metrics::{Instrument, InstrumentKind, RecordOutcome, ValueType};
pub use pipeline::{
    DropReason, ExportPipeline, ExporterSettings, PipelineStats, SettingsError, Signal,
};
pub use shield::{
    ContentPolicy, KnownValueScanner, ScrubReport, SecretScanner, TelemetryShield,
    scrub_telemetry_attributes,
};
pub use span::{Attribute, AttributeValue, SpanKind, SpanRecord, SpanStatus};
pub use status::StatusTarget;
pub use trace_context::{SessionTraceIds, SpanId, TraceContext, TraceId, TraceparentError};
pub use vendor::VendorProfile;

/// The OTLP protobuf messages, re-exported so tests and later milestones
/// decode exactly what the exporter encodes.
pub use opentelemetry_proto as proto;
