// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 webhook transport: `POST /api/v1/channels/telegram/webhook/{secret}`.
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

/// `POST /api/v1/channels/telegram/webhook/{secret}` — accept one
/// Telegram `Update` from a bot whose webhook URL was previously
/// configured to call this endpoint.
///
/// Behaviour:
/// 1. Look up the channels row whose `webhook_secret = secret` via the
///    cross-tenant [`ah_bot_manager::ChannelStore::find_by_webhook_secret`]
///    method.  No match → 404 (indistinguishable from an unknown
///    route; see module docs).
/// 2. Deliver the parsed [`Update`] onto the worker's inbox via the
///    [`ah_bot_manager::WebhookInboxRegistry`].  No registered inbox →
///    503 so Telegram retries once the worker comes back up.
/// 3. On success, return 200 with an empty JSON body.
pub async fn handle_webhook(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    Json(update): Json<Update>,
) -> Response {
    // Step 1: resolve the channel row that owns this secret.
    let row = match state.channel_store.find_by_webhook_secret(&secret).await {
        Ok(Some(r)) => r,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "telegram_webhook: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    // Step 2: deliver to the worker's inbox.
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
            // it).  503 prompts Telegram to retry — preferable to
            // dropping the update silently.
            tracing::warn!(
                channel_id = %row.id,
                "telegram_webhook: no worker inbox registered; signalling retry"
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
