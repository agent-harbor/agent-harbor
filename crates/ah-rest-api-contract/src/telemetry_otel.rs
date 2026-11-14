// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for the OpenTelemetry exporter health surface
//! (OpenTelemetry-Observability-Export milestone M5).
//!
//! Endpoints (`specs/OpenTelemetry-Observability-Export.md` § "REST and WebUI
//! Diagnostic Surface", `specs/REST-Service/API.md` § "OpenTelemetry Export
//! Health"):
//!
//! - `GET  /api/v1/telemetry/otel/status` → [`TelemetryOtelStatusResponse`]
//! - `POST /api/v1/telemetry/otel/test-export` ← [`TelemetryOtelTestExportRequest`]
//!   → [`TelemetryOtelTestExportResponse`]
//!
//! These mirror the `ah telemetry status --json` and `ah telemetry
//! test-export --json` documents (the server builds them from the same
//! library functions) in the REST API's camelCase. They are kept independent
//! of the exporter crate so the contract carries no exporter dependency. By
//! construction they hold counters, presets, protocols and endpoints (which
//! validation guarantees carry no user-info): never a header, a credential
//! value or the self-test's canary.

use serde::{Deserialize, Serialize};

/// The server's own `[telemetry.otel]` table, as the status document
/// describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOtelConfigured {
    /// Whether export is enabled.
    pub enabled: bool,
    /// The preset (`langfuse`, `datadog`, `grafana`, `honeycomb`, `custom`).
    pub preset: String,
    /// `otlp-http` or `otlp-grpc`.
    pub protocol: String,
    /// The resolved collector endpoint, when it resolves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Where the table came from: `configuration` (the host's layers) or
    /// `inherited`.
    pub source: String,
    /// Why the table cannot export (a validation error, or a missing
    /// credential naming its variable — never its value).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One `ah.otel.exporter.dropped_items` series of one exporter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOtelDroppedCount {
    /// `ah.otel.signal`: `spans` or `metrics`.
    pub signal: String,
    /// `ah.otel.reason`: `queue_full`, `timeout` or `upstream_error`.
    pub reason: String,
    /// Items dropped.
    pub count: u64,
}

/// One exporter's reported status (one process's status file).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOtelProcess {
    /// `ah-server`, `ah-recorder`, `llm-api-proxy`, `ah-cli`, …
    pub component: String,
    /// Its process id.
    pub pid: u32,
    /// The pipeline's number within its process.
    pub instance: u64,
    /// The preset.
    pub preset: String,
    /// `otlp-http` or `otlp-grpc`.
    pub protocol: String,
    /// The collector endpoint.
    pub endpoint: String,
    /// When the exporter started (Unix milliseconds).
    pub started_at_unix_ms: u64,
    /// When it last reported (Unix milliseconds).
    pub updated_at_unix_ms: u64,
    /// `active` (running and fresh), `stale` (its process died without
    /// shutting the exporter down) or `stopped`.
    pub state: String,
    /// Spans waiting in its queue.
    pub queue_depth: usize,
    /// The queue's capacity (`max_queue_size`).
    pub max_queue_size: usize,
    /// Spans its collector accepted.
    pub exported_spans: u64,
    /// Metric points its collector accepted.
    pub exported_metric_points: u64,
    /// Items it dropped, all series.
    pub dropped_items: u64,
    /// Items it dropped, per series.
    #[serde(default)]
    pub dropped: Vec<TelemetryOtelDroppedCount>,
    /// Secret occurrences its scrubber replaced before queueing.
    pub redactions_applied: u64,
}

/// Sums over the active exporters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOtelTotals {
    /// Active exporters.
    pub active_exporters: usize,
    /// Spans waiting in their queues.
    pub queue_depth: usize,
    /// Spans accepted by their collectors.
    pub exported_spans: u64,
    /// Metric points accepted by their collectors.
    pub exported_metric_points: u64,
    /// Items they dropped.
    pub dropped_items: u64,
    /// Secret occurrences their scrubbers replaced.
    pub redactions_applied: u64,
}

/// Response for `GET /api/v1/telemetry/otel/status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOtelStatusResponse {
    /// The server's own `[telemetry.otel]` table (`None`: none configured).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured: Option<TelemetryOtelConfigured>,
    /// Every exporter on this host that reports status, newest update first.
    #[serde(default)]
    pub processes: Vec<TelemetryOtelProcess>,
    /// Sums over the active exporters.
    pub totals: TelemetryOtelTotals,
}

/// Request body for `POST /api/v1/telemetry/otel/test-export` (optional).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TelemetryOtelTestExportRequest {
    /// How long to wait for the collector, in seconds (1–60, default 15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

/// Response for `POST /api/v1/telemetry/otel/test-export`: what the
/// collector accepted of the synthetic trace and whether the secret shield
/// replaced the canary. The canary itself is never returned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TelemetryOtelTestExportResponse {
    /// `true` when the collector accepted the whole trace and the canary was
    /// replaced.
    pub ok: bool,
    /// The collector accepted every span (2xx / gRPC OK) and nothing was
    /// dropped.
    pub accepted: bool,
    /// The secret shield replaced the canary before serialization.
    pub canary_replaced: bool,
    /// The collector endpoint.
    pub endpoint: String,
    /// The preset.
    pub preset: String,
    /// Spans the collector accepted.
    pub exported_spans: u64,
    /// Spans in the synthetic trace.
    pub expected_spans: u64,
    /// Metric points the collector accepted.
    pub exported_metric_points: u64,
    /// Items the exporter dropped.
    pub dropped_items: u64,
    /// Canary occurrences the shield replaced.
    pub canary_redactions: u64,
    /// The synthetic trace's id (to find it at the collector).
    pub trace_id: String,
    /// Which check failed, when `ok` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
