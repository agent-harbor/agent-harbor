// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/inbound-email/messages` — the provider-neutral inbound
//! message API. The HTTP shell around [`crate::inbound_email::InboundEmailApi`]:
//! it passes the request path, headers and body through and maps the outcome
//! to the status codes of `specs/Communication-Channels.md`
//! §"The inbound message API".
//!
//! The route is exempt from the tenant middleware: an adapter authenticates
//! with its own request signature, not a user session.

use axum::{
    Json,
    body::Body,
    extract::{OriginalUri, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

use crate::inbound_email::{InboundAcceptance, InboundRejection, RETRY_AFTER_SECS};
use crate::state::AppState;

/// Accept one raw RFC 5322 message from a mail adapter.
#[utoipa::path(
    post,
    path = "/api/v1/inbound-email/messages",
    params(
        ("X-AH-Envelope-To" = String, Header, description = "One envelope recipient (RCPT TO) per header field; repeat the header for several recipients (at most 50). The routing key."),
        ("X-AH-Envelope-From" = Option<String>, Header, description = "Envelope sender (MAIL FROM); empty or absent for the null reverse-path. Informational."),
        ("X-AH-Received-At" = String, Header, description = "When the provider received the message, RFC 3339."),
        ("X-AH-Signature" = String, Header, description = "`keyid=<id>, ts=<unix>, nonce=<random>, sig=<hex>`: HMAC-SHA256 under the adapter's key over the canonical signing string of Communication-Channels.md."),
    ),
    request_body(
        content = String,
        content_type = "message/rfc822",
        description = "The raw RFC 5322 message, byte-for-byte as received."
    ),
    responses(
        (status = 202, description = "Accepted for processing (`{\"status\":\"accepted\"}`), or a retry of an accepted delivery (`{\"status\":\"duplicate\"}`)"),
        (status = 400, description = "Malformed request or message"),
        (status = 401, description = "Missing or invalid signature, unknown or revoked key, stale timestamp, or a nonce reused for different content"),
        (status = 413, description = "The message exceeds `inbound-email.max-message-bytes`"),
        (status = 503, description = "Temporary failure; retry with backoff (see `Retry-After`)")
    ),
    tag = "inbound-email"
)]
pub async fn receive_message(
    State(state): State<AppState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match state.inbound_email.process(uri.path(), &headers, body).await {
        Ok(InboundAcceptance::Duplicate) => {
            (StatusCode::ACCEPTED, Json(json!({ "status": "duplicate" }))).into_response()
        }
        Ok(InboundAcceptance::Accepted | InboundAcceptance::DroppedByDmarc) => {
            // A DMARC drop is acknowledged like an acceptance: the adapter
            // cannot change the verdict by retrying.
            (StatusCode::ACCEPTED, Json(json!({ "status": "accepted" }))).into_response()
        }
        Err(rejection) => rejection_response(&rejection),
    }
}

fn rejection_response(rejection: &InboundRejection) -> Response {
    match rejection {
        InboundRejection::Malformed(message) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "malformed", "message": message })),
        )
            .into_response(),
        // One undifferentiated answer for every authentication failure, so the
        // response is no oracle for which key ids exist; the reason is logged.
        InboundRejection::Unauthorized(_) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response(),
        InboundRejection::TooLarge(limit) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "too_large", "max_message_bytes": limit })),
        )
            .into_response(),
        InboundRejection::Unavailable(message) => {
            let mut response = (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "unavailable", "message": message })),
            )
                .into_response();
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECS));
            response
        }
    }
}
