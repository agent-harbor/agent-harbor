// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session telemetry ingest: OTLP/HTTP from inside a session's sandbox,
//! forwarded to the session's collector.
//!
//! - `POST /api/v1/telemetry/otel/ingest/v1/traces`
//! - `POST /api/v1/telemetry/otel/ingest/v1/metrics`
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Exporter
//! Lifecycle" ("Telemetry from inside a sandbox") and
//! `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7 ("Necessary
//! services"). A process inside a sandbox (the request-capture wrapper)
//! cannot reach the configured collector, and the collector is never opened
//! to the sandbox: the process exports to these routes on the daemon's
//! session listener instead (`AH_TELEMETRY_RELAY`, [`ah_otel::relay`]).
//!
//! **Authentication.** The session's capability token and nothing else,
//! checked by the data-auth layer
//! ([`crate::data_auth::is_session_telemetry_route`]); a request without it is
//! refused `401` before it reaches a handler, on the session listener and the
//! main port alike. An SDK token is refused too: it does not name one
//! session.
//!
//! **What is forwarded, and where.** The body is the OTLP/HTTP request as
//! the exporter sent it (`application/x-protobuf`; another media type is
//! `415`, a body that does not decode `400`). It goes to the token's
//! session's own `[telemetry.otel]` table's collector
//! ([`crate::session_otel`]) — never the daemon's host table, and never a
//! destination the request names — through an exporter of this server's
//! ([`crate::session_otel::SessionTableExporters`]). On the way
//! [`ah_otel::relay`] re-applies that table's content policy and the
//! recorder's telemetry shield, stamps every span `ah.session_id` = the
//! token's session (replacing whatever the sender set), and sets the
//! resource's `service.name` and environment to the table's; trace context
//! and everything else stay as sent.
//!
//! **Answers** (<https://opentelemetry.io/docs/specs/otlp/#otlphttp-response>):
//! `200` with the OTLP response message once the telemetry is queued; a
//! session whose configuration exports nothing gets `200` with a partial
//! success rejecting every item, so its exporter does not retry; a
//! configuration that cannot be resolved, or an exporter that cannot start,
//! is `503`. Queuing never waits on the collector.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::data_auth::DataPrincipal;
use crate::state::AppState;

/// The largest request body accepted (16 MiB). A batch of the exporter's
/// default 512 spans fits easily unless it carries prompt content, whose
/// events are capped at 64 KiB each; a larger request is refused (`413`) and
/// the exporter drops that batch and counts it.
pub const MAX_INGEST_BYTES: usize = 16 * 1024 * 1024;

/// Which OTLP signal a request carries.
#[derive(Debug, Clone, Copy)]
enum Signal {
    Traces,
    Metrics,
}

/// `POST /api/v1/telemetry/otel/ingest/v1/traces`.
pub async fn post_traces(
    State(state): State<AppState>,
    principal: Option<axum::Extension<DataPrincipal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    ingest(&state, principal, &headers, &body, Signal::Traces).await
}

/// `POST /api/v1/telemetry/otel/ingest/v1/metrics`.
pub async fn post_metrics(
    State(state): State<AppState>,
    principal: Option<axum::Extension<DataPrincipal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    ingest(&state, principal, &headers, &body, Signal::Metrics).await
}

fn protobuf(status: StatusCode, body: Vec<u8>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, ah_otel::relay::PROTOBUF_CONTENT_TYPE)],
        body,
    )
        .into_response()
}

/// The OTLP answer rejecting every item of `body` for `reason`: a partial
/// success, so the exporter neither retries nor counts a failure.
fn reject_all(signal: Signal, body: &[u8], reason: &str) -> Response {
    let encoded = match signal {
        Signal::Traces => {
            ah_otel::relay::traces_response(ah_otel::relay::span_count(body).max(1), reason)
        }
        Signal::Metrics => {
            ah_otel::relay::metrics_response(ah_otel::relay::point_count(body).max(1), reason)
        }
    };
    protobuf(StatusCode::OK, encoded)
}

async fn ingest(
    state: &AppState,
    principal: Option<axum::Extension<DataPrincipal>>,
    headers: &HeaderMap,
    body: &[u8],
    signal: Signal,
) -> Response {
    let session_id = match principal.map(|axum::Extension(principal)| principal) {
        Some(DataPrincipal::AgentSession { session_id, .. }) if !session_id.is_empty() => {
            session_id
        }
        _ => {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "AhSessionToken")],
                "the telemetry ingest takes the session's capability token (AH_SESSION_TOKEN)",
            )
                .into_response();
        }
    };
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase());
    if media_type.as_deref() != Some(ah_otel::relay::PROTOBUF_CONTENT_TYPE) {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "the telemetry ingest takes OTLP/HTTP binary protobuf (application/x-protobuf)",
        )
            .into_response();
    }

    let session = match state.session_store.get_session(&session_id).await {
        Ok(Some(session)) => session.session,
        Ok(None) => {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "AhSessionToken")],
                "the session capability token's session does not exist",
            )
                .into_response();
        }
        Err(error) => {
            tracing::warn!(%session_id, error = %format!("{error:#}"), "telemetry ingest: cannot look up the session");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "cannot look up the session",
            )
                .into_response();
        }
    };
    let scope = crate::session_otel::session_scope(&state.db, &session).await;
    let table = match crate::session_otel::session_otel_table(&state.db, &session, &scope).await {
        Ok(Some(table)) if table.enabled => table,
        Ok(_) => {
            return reject_all(
                signal,
                body,
                "the session's configuration exports no telemetry",
            );
        }
        Err(error) => {
            tracing::warn!(%session_id, %error, "telemetry ingest: cannot resolve the session's [telemetry.otel] configuration");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "cannot resolve the session's telemetry configuration",
            )
                .into_response();
        }
    };
    let pipeline = match state.session_exporters.pipeline_for(&table, &|name| {
        ah_proc_contain::server_secrets::var(name).ok()
    }) {
        Ok(Some(pipeline)) => pipeline,
        Ok(None) => {
            return reject_all(
                signal,
                body,
                "the session's configuration exports no telemetry",
            );
        }
        Err(error) => {
            tracing::warn!(%session_id, %error, "telemetry ingest: the session's exporter cannot start");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "the session's telemetry exporter cannot start",
            )
                .into_response();
        }
    };

    let shield = ah_recorder::telemetry::recorder_telemetry_shield();
    let forwarded = match signal {
        Signal::Traces => ah_otel::relay::forward_traces(
            &pipeline,
            body,
            &session_id,
            &shield,
            &ah_otel::ContentPolicy::from_config(&table),
        ),
        Signal::Metrics => ah_otel::relay::forward_metrics(&pipeline, body, &shield),
    };
    match forwarded {
        Ok(report) => {
            tracing::debug!(
                %session_id,
                ?signal,
                items = report.items,
                redactions = report.redactions,
                content_removed = report.content_removed,
                "telemetry ingest: forwarded to the session's collector"
            );
            protobuf(
                StatusCode::OK,
                match signal {
                    Signal::Traces => ah_otel::relay::traces_response(0, ""),
                    Signal::Metrics => ah_otel::relay::metrics_response(0, ""),
                },
            )
        }
        Err(error) => (StatusCode::BAD_REQUEST, error.to_string()).into_response(),
    }
}
