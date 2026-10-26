// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's breakage-report outbox routes
//! (`specs/Breakage-Ingestion-API.md` § Architecture; milestone BI5b of
//! `milestones/2026-10-23-Breakage-Ingestion-API.milestones.org`).
//!
//! - `POST /api/v1/breakage-reports/outbox`: another AH process (the LLM
//!   proxy, an `ah` command, the browser automation host) hands the daemon a
//!   `BreakageEvent` in its wire form
//!   (`ah_breakage_report::BreakageEvent::to_json_bytes`). The body is
//!   validated by the shared validator before anything is counted: `202
//!   {outcome}` when it was accepted into the outbox (or dropped by the
//!   subsystem allow-list, which the caller cannot change), `422` with the
//!   reason code and pointer when it was refused, `400` for a body that is
//!   not JSON and `413` for one larger than a report may be. A refused event
//!   leaves no trace in the outbox, and no answer repeats any part of it.
//! - `GET /api/v1/breakage-reports/preview`: the exact bodies the sender will
//!   post, each as a JSON string so that its bytes survive re-encoding, and
//!   the consent gate's verdict (`ah breakage-reports preview` and
//!   `status`).
//!
//! Both are local routes of the open server, admitted by
//! `crate::data_auth::authorize_breakage_reports_route`: the GUI token or a
//! validated REST credential (and the WebUI cookie for the preview), never a
//! session capability token, because an agent holds that token and must not
//! fill the operator's outbox with events sent under the operator's
//! installation.

use std::sync::Arc;

use ah_breakage_report::RejectionReason;
use ah_breakage_report::client::{GateMode, OutboxPreview, OutboxRecord, OutboxService};
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::error::ServerError;
use crate::state::AppState;

/// The outbox route, relative to the server root.
pub const OUTBOX_PATH: &str = "/api/v1/breakage-reports/outbox";
/// The preview route, relative to the server root.
pub const PREVIEW_PATH: &str = "/api/v1/breakage-reports/preview";

/// The largest body the outbox route reads: twice a report's limit, so that
/// a too-large event is answered `413` by the validator's own size check
/// rather than cut off by the extractor.
pub const OUTBOX_BODY_LIMIT: usize = 2 * ah_breakage_report::MAX_REPORT_BYTES;

fn service(state: &AppState) -> Result<Arc<OutboxService>, ServerError> {
    state.config.breakage_reports.clone().ok_or_else(|| {
        ServerError::ServiceUnavailable(
            "this server holds no breakage-reports outbox; only the device daemon sends \
             breakage reports"
                .to_string(),
        )
    })
}

/// The spelling of a gate mode in the preview (`send`, `dry_run`, `off`).
pub fn mode_str(mode: GateMode) -> &'static str {
    match mode {
        GateMode::Send => "send",
        GateMode::DryRun => "dry_run",
        GateMode::Off(_) => "off",
    }
}

/// `POST /api/v1/breakage-reports/outbox`; see the module documentation.
pub async fn post_outbox_event(
    State(state): State<AppState>,
    body: Bytes,
) -> Result<Response, ServerError> {
    let service = service(&state)?;
    match service.submit(&body) {
        Ok(record) => {
            let outcome = match record {
                OutboxRecord::Recorded(outcome) => match outcome {
                    ah_breakage_report::RecordOutcome::Counted => "counted",
                    ah_breakage_report::RecordOutcome::NewKey => "new_key",
                    ah_breakage_report::RecordOutcome::Overflow => "overflow",
                    ah_breakage_report::RecordOutcome::ClockOutOfRange => "clock_out_of_range",
                },
                OutboxRecord::SubsystemNotAllowed => "subsystem_not_allowed",
            };
            Ok((StatusCode::ACCEPTED, Json(json!({ "outcome": outcome }))).into_response())
        }
        Err(rejection) => {
            // The reason code and the pointer are built from schema names
            // only; the refused value is never repeated, here or in a log.
            let reason = rejection.reason();
            let detail = format!(
                "breakage event refused: {} at pointer {:?}",
                reason.as_str(),
                rejection.pointer()
            );
            tracing::info!(
                target: "ah_breakage_reports",
                reason = reason.as_str(),
                pointer = rejection.pointer(),
                "refused a breakage event"
            );
            Err(match reason {
                RejectionReason::BodyTooLarge => ServerError::PayloadTooLarge(detail),
                RejectionReason::MalformedJson => ServerError::BadRequest(detail),
                _ => ServerError::UnprocessableEntity(detail),
            })
        }
    }
}

/// The preview as the route answers it.
pub fn preview_json(preview: &OutboxPreview) -> Value {
    let mode = preview.decision.mode();
    let off_reason = match mode {
        GateMode::Off(reason) => Value::String(reason.as_str().to_string()),
        _ => Value::Null,
    };
    let reports: Vec<Value> = preview
        .reports
        .iter()
        // The canonical serialization is UTF-8 JSON; a lossy conversion
        // never alters it.
        .map(|bytes| Value::String(String::from_utf8_lossy(bytes).into_owned()))
        .collect();
    json!({
        "mode": mode_str(mode),
        "off_reason": off_reason,
        "reports": reports,
        "open_keys": preview.open_keys,
        "stats": {
            "overflow_events": preview.stats.overflow_events,
            "dropped_queue_full": preview.stats.dropped_queue_full,
            "refused_at_close": preview.stats.refused_at_close,
            "clock_out_of_range": preview.stats.clock_out_of_range,
        },
    })
}

/// `GET /api/v1/breakage-reports/preview`; see the module documentation.
pub async fn get_preview(State(state): State<AppState>) -> Result<Json<Value>, ServerError> {
    let service = service(&state)?;
    // Building the gate resolves the configuration files: off the async
    // workers.
    let preview = tokio::task::spawn_blocking(move || service.preview())
        .await
        .map_err(|error| ServerError::Internal(format!("breakage reports preview: {error}")))?;
    Ok(Json(preview_json(&preview)))
}
