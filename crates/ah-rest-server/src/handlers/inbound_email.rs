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
//!
//! Also the agent-mailbox relay webhooks (Inbound Email M8,
//! [`crate::inbound_email::relay`]): `POST /api/v1/inbound-email/relay/
//! {mailgun/mime, sendgrid, postmark}`, authenticated by the relay provider's
//! own scheme and likewise tenant-exempt.

use axum::{
    Json,
    body::Body,
    extract::{OriginalUri, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

use ah_bot_manager::RelayProvider;

use crate::inbound_email::relay::RelayRejection;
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

/// Mailgun route webhook for agent mailboxes (the route URL must end in
/// `mime`, so Mailgun posts the raw message as `body-mime`).
#[utoipa::path(
    post,
    path = "/api/v1/inbound-email/relay/mailgun/mime",
    request_body(content = String, content_type = "application/x-www-form-urlencoded", description = "Mailgun route forward payload (urlencoded; multipart is accepted too) with `body-mime`, `recipient`, `sender`, `timestamp`, `token`, `signature`."),
    responses(
        (status = 200, description = "Accepted for processing"),
        (status = 400, description = "Malformed payload, no raw message (`body-mime`) or no `recipient`"),
        (status = 401, description = "Signature verification failed"),
        (status = 404, description = "No Mailgun signing key is configured"),
        (status = 413, description = "The message exceeds `inbound-email.max-message-bytes`"),
        (status = 503, description = "Temporary failure; Mailgun retries")
    ),
    tag = "inbound-email"
)]
pub async fn receive_mailgun(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    relay(&state, RelayProvider::Mailgun, headers, body).await
}

/// SendGrid Inbound Parse webhook for agent mailboxes ("POST the raw, full
/// MIME message" must be enabled).
#[utoipa::path(
    post,
    path = "/api/v1/inbound-email/relay/sendgrid",
    request_body(content = String, content_type = "multipart/form-data", description = "SendGrid Inbound Parse payload with the raw message (`email`) and `envelope`."),
    responses(
        (status = 200, description = "Accepted for processing"),
        (status = 400, description = "Malformed payload, no raw message (`email`) or no `envelope`"),
        (status = 401, description = "SendGrid ECDSA signature (Parse webhook security policy) missing or invalid, or stale timestamp"),
        (status = 404, description = "No SendGrid verification key is configured"),
        (status = 413, description = "The message exceeds `inbound-email.max-message-bytes`"),
        (status = 503, description = "Temporary failure; SendGrid retries")
    ),
    tag = "inbound-email"
)]
pub async fn receive_sendgrid(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    relay(&state, RelayProvider::Sendgrid, headers, body).await
}

/// Postmark inbound webhook for agent mailboxes ("Include raw email content
/// in JSON payload" must be enabled).
#[utoipa::path(
    post,
    path = "/api/v1/inbound-email/relay/postmark",
    request_body(content = String, content_type = "application/json", description = "Postmark inbound webhook JSON with `RawEmail` and `OriginalRecipient`."),
    responses(
        (status = 200, description = "Accepted for processing"),
        (status = 400, description = "Malformed payload, no `RawEmail` or no `OriginalRecipient`"),
        (status = 401, description = "Basic credentials missing or wrong"),
        (status = 404, description = "No Postmark credentials are configured"),
        (status = 413, description = "The message exceeds `inbound-email.max-message-bytes`"),
        (status = 503, description = "Temporary failure; Postmark retries")
    ),
    tag = "inbound-email"
)]
pub async fn receive_postmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    relay(&state, RelayProvider::Postmark, headers, body).await
}

async fn relay(
    state: &AppState,
    provider: RelayProvider,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match state.inbound_email.receive_relay(provider, &headers, body).await {
        // The providers expect 200; a DMARC drop and a duplicate are
        // acknowledged alike, because a retry cannot change them.
        Ok(_) => (StatusCode::OK, Json(json!({ "status": "accepted" }))).into_response(),
        Err(RelayRejection::NotConfigured) => {
            (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" }))).into_response()
        }
        Err(RelayRejection::Inbound(rejection)) => rejection_response(&rejection),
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
