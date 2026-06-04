// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified chat webhook transport: `POST /api/v1/chat/{network}/webhook/{secret}`.
//!
//! Per-network branches:
//!
//! - `network = "telegram"` (M6): look up the channels row whose
//!   `webhook_secret` matches `secret`, parse the body as a Telegram
//!   `Update`, deliver it to the worker's inbox via the
//!   [`ah_bot_manager::WebhookInboxRegistry`].
//!
//! - `network = "slack"` (Slack-Chat M1): verify the
//!   `X-Slack-Signature` HMAC over the raw body, short-circuit
//!   `url_verification` envelopes back to Slack within 3 s (per
//!   Slack's SLA), and dispatch `event_callback` envelopes to the
//!   M1 [`crate::slack_inbound::SlackInboundDispatcher`] (or 202
//!   accept-without-route when no dispatcher is wired up).
//!
//! Unknown `network` segments return 404 (uniform with axum's
//! unregistered-route response — the `secret` is the only auth gate
//! and we don't reveal which networks have any active routing).
//!
//! # Slack signature verification
//!
//! Slack signs every inbound Events / Interactivity request with
//! `v0=HMAC-SHA256(signing_secret, "v0:" + ts + ":" + body)` and the
//! companion `X-Slack-Request-Timestamp` header.  The handler
//! verifies both against the install row's signing secret (stored as
//! JSON in `chat_org_installs.install_metadata.signing_secret`).
//! Per Slack's docs, requests whose timestamp is more than 5 minutes
//! off MUST be rejected — see
//! [`ah_bot_manager::adapters::slack::signature::verify_signature`].

use crate::slack_inbound::SlackInboundDispatcher;
use crate::state::AppState;
use ah_bot_manager::adapters::slack::{events as slack_events, signature as slack_sig};
use ah_bot_manager::{ChatOrgInstall, SlackApiClient, Update};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;

/// Networks the unified webhook handler accepts.
const SUPPORTED_NETWORKS: &[&str] = &["telegram", "slack"];

/// `POST /api/v1/chat/{network}/webhook/{secret}`.
///
/// Routes by `{network}` to the per-network handler.  Any unknown
/// network returns the same generic 404 axum produces for an
/// unregistered route — the `secret` is the only auth gate, and
/// shape-matching on path components must not leak which routes
/// are active.
pub async fn handle_webhook(
    State(state): State<AppState>,
    Path((network, secret)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !SUPPORTED_NETWORKS.contains(&network.as_str()) {
        return generic_404();
    }
    match network.as_str() {
        "telegram" => handle_telegram(state, secret, body).await,
        "slack" => handle_slack(state, secret, headers, body).await,
        _ => generic_404(),
    }
}

// ---------------------------------------------------------------------------
// Telegram branch (M6 path, body-as-Update reconstructed from raw bytes)
// ---------------------------------------------------------------------------

async fn handle_telegram(state: AppState, secret: String, body: Bytes) -> Response {
    // Parse the body as a Telegram Update.  Malformed JSON → 400.
    let update: Update = match serde_json::from_slice(&body) {
        Ok(u) => u,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/telegram: malformed Update; returning 400");
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };

    let row = match state.channel_store.find_by_webhook_secret(&secret).await {
        Ok(Some(r)) => r,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/telegram: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    if row.channel_type != "telegram" {
        tracing::warn!(
            channel_id = %row.id,
            row_type = %row.channel_type,
            "chat_webhook/telegram: channel_type mismatch; returning 404"
        );
        return generic_404();
    }

    match state.webhook_inboxes.deliver(&row.id, update).await {
        Ok(()) => ok_empty_json(),
        Err(()) => {
            tracing::warn!(
                channel_id = %row.id,
                "chat_webhook/telegram: no worker inbox registered; signalling retry"
            );
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONTENT_TYPE, "application/json")],
                "{\"error\":\"worker_offline\"}",
            )
                .into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// Slack branch (Slack-Chat M1)
// ---------------------------------------------------------------------------

async fn handle_slack(
    state: AppState,
    secret: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Step 1: resolve the install by webhook-routing secret.
    let install = match state.chat_org_installs.find_by_webhook_secret("slack", &secret).await {
        Ok(Some(i)) => i,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/slack: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    // Step 2: pull the signing secret from install_metadata JSON.
    let metadata = install.metadata_json();
    let signing_secret = match metadata.get("signing_secret").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            tracing::warn!(
                install_id = install.id,
                "chat_webhook/slack: install_metadata missing signing_secret"
            );
            return generic_404();
        }
    };

    // Step 3: verify signature (with replay-window check).
    let sig_header = headers
        .get(slack_sig::SLACK_SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ts_header = headers
        .get(slack_sig::SLACK_TIMESTAMP_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let now = chrono::Utc::now().timestamp();
    if let Err(err) =
        slack_sig::verify_signature(signing_secret.as_bytes(), ts_header, &body, sig_header, now)
    {
        tracing::warn!(
            install_id = install.id,
            error = ?err,
            "chat_webhook/slack: signature verification failed; returning 401"
        );
        return (StatusCode::UNAUTHORIZED, "").into_response();
    }

    // Step 4: parse the envelope.  Malformed JSON → 400.
    let envelope: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/slack: malformed envelope JSON; returning 400"
            );
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };

    // Step 5: url_verification handshake — must return 200 with the
    // challenge value within 3s per Slack's SLA.  Special-cased
    // BEFORE the dispatcher to keep latency bounded.
    if envelope.get("type").and_then(|v| v.as_str()) == Some("url_verification") {
        let challenge = envelope.get("challenge").and_then(|v| v.as_str()).unwrap_or("");
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::json!({ "challenge": challenge }).to_string(),
        )
            .into_response();
    }

    // Step 6: event_callback — parse and dispatch (or 202 when no
    // dispatcher is wired).
    let parsed = match slack_events::parse_inbound(&envelope) {
        Some(p) => p,
        None => {
            // Acknowledge with 200 — events we don't model are not
            // errors; Slack must not retry.
            return ok_empty_json();
        }
    };

    let Some(dispatcher) = state.slack_dispatcher.clone() else {
        // Signature verified, payload parsed — we accept the event
        // but have no dispatcher to route it.  Return 202 so Slack
        // does NOT retry (200/202 both suppress retry).
        tracing::info!(
            install_id = install.id,
            event_channel = %parsed.channel,
            "chat_webhook/slack: parsed event with no dispatcher; accepting"
        );
        return (
            StatusCode::ACCEPTED,
            [(header::CONTENT_TYPE, "application/json")],
            "{}",
        )
            .into_response();
    };

    let client = resolve_slack_client(&state, &install);
    if let Err(err) = dispatch_slack(dispatcher, install.clone(), parsed, client).await {
        tracing::warn!(
            install_id = install.id,
            error = %err,
            "chat_webhook/slack: dispatcher returned error; surfacing 500"
        );
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    ok_empty_json()
}

async fn dispatch_slack(
    dispatcher: Arc<dyn SlackInboundDispatcher>,
    install: ChatOrgInstall,
    event: slack_events::ParsedSlackEvent,
    client: Arc<dyn SlackApiClient>,
) -> anyhow::Result<()> {
    dispatcher.dispatch(install, event, client).await
}

fn resolve_slack_client(state: &AppState, install: &ChatOrgInstall) -> Arc<dyn SlackApiClient> {
    if let Some(resolver) = state.slack_api_per_row.as_ref() {
        return resolver.resolve(install);
    }
    // Production fallback — a freshly-constructed RealSlackApiClient
    // for every dispatch.  Cheap (it's a `reqwest::Client` clone) and
    // adapter methods are idempotent w.r.t. construction.
    Arc::new(ah_bot_manager::RealSlackApiClient::new())
}

fn ok_empty_json() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        "{}",
    )
        .into_response()
}

fn generic_404() -> Response {
    (StatusCode::NOT_FOUND, "").into_response()
}
