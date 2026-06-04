// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 unified webhook transport: `POST /api/v1/chat/{network}/webhook/{secret}`.
//!
//! Renamed from `telegram_webhook.rs` in M6.  The `{network}` segment
//! dispatches to the right per-network parser; M6 only ships Telegram
//! (so any other value returns 404 — the same shape an unknown route
//! returns, per the security note below).
//!
//! Parses Telegram's `Update` JSON the same way the long-poll loop does
//! and routes it to the per-bot worker that owns `secret`.  The
//! supervisor's M4 `WebhookInboxRegistry` indexes running workers by
//! `channel_id`; we resolve `channel_id` from `webhook_secret` via a
//! cross-tenant DB lookup and then push the update onto the worker's
//! inbox mpsc.  From there the worker drives the same dispatcher path
//! the long-poll worker uses, so the persist → handler → route_to_channel
//! sequence is shared.
//!
//! # Security
//!
//! The `secret` URL component is the only authorization gate.  Telegram
//! is the legitimate caller (a fresh 32-hex-char secret minted via
//! `setWebhook`), so we treat any path with an unknown secret like a
//! missing route: the handler returns the same generic 404 response
//! body axum produces for a route that was never registered.  No
//! detail about which secrets exist or how the lookup failed is
//! returned — the failure mode is indistinguishable from "no such
//! endpoint".

use crate::state::AppState;
use ah_bot_manager::Update;
use axum::{
    Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

/// Networks the M6 webhook handler accepts.  Any segment outside this
/// list returns the same generic 404 an unregistered route produces.
const SUPPORTED_NETWORKS: &[&str] = &["telegram"];

/// `POST /api/v1/chat/{network}/webhook/{secret}` — accept one inbound
/// update from a bot whose webhook URL was previously configured to
/// call this endpoint.
///
/// Behaviour:
/// 1. Validate the `{network}` segment.  Unknown networks → 404 (the
///    cutover is clean; old `/api/v1/channels/telegram/...` routes are
///    not aliased).
/// 2. Look up the channels row whose `webhook_secret = secret` via the
///    cross-tenant [`ah_bot_manager::ChannelStore::find_by_webhook_secret`]
///    method.  No match → 404 (indistinguishable from an unknown
///    route; see module docs).
/// 3. Cross-check the resolved row's `channel_type` matches the
///    requested `{network}`.  Mismatch → 404 (a Slack secret cannot
///    redeem under the Telegram path).
/// 4. Deliver the parsed [`Update`] onto the worker's inbox via the
///    [`ah_bot_manager::WebhookInboxRegistry`].  No registered inbox →
///    503 so Telegram retries once the worker comes back up.
/// 5. On success, return 200 with an empty JSON body.
pub async fn handle_webhook(
    State(state): State<AppState>,
    Path((network, secret)): Path<(String, String)>,
    Json(update): Json<Update>,
) -> Response {
    // Step 1: validate the network segment.
    if !SUPPORTED_NETWORKS.contains(&network.as_str()) {
        return generic_404();
    }

    // Step 2: resolve the channel row that owns this secret.
    let row = match state.channel_store.find_by_webhook_secret(&secret).await {
        Ok(Some(r)) => r,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    // Step 3: confirm the row's channel_type matches the path segment.
    if row.channel_type != network {
        tracing::warn!(
            channel_id = %row.id,
            row_type = %row.channel_type,
            path_network = %network,
            "chat_webhook: channel_type mismatch; returning 404"
        );
        return generic_404();
    }

    // Step 4: deliver to the worker's inbox.
    match state.webhook_inboxes.deliver(&row.id, update).await {
        Ok(()) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            "{}",
        )
            .into_response(),
        Err(()) => {
            // The row exists but no inbox is registered (worker not
            // running, just respawning, or this server doesn't host
            // it).  503 prompts the upstream platform to retry.
            tracing::warn!(
                channel_id = %row.id,
                "chat_webhook: no worker inbox registered; signalling retry"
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

/// Build the same 404 response axum would return for an unknown route
/// so attackers cannot distinguish "wrong secret" from "no such route".
fn generic_404() -> Response {
    (StatusCode::NOT_FOUND, "").into_response()
}
