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
//! - `network = "github"`: every installation of the Agent Harbor GitHub
//!   App delivers to the App's single webhook URL, so the handler verifies
//!   the App-level `X-Hub-Signature-256` (`ServerConfig::github_webhook_secret`)
//!   before reading anything else and resolves the install by the signed
//!   payload's `installation.id`; the `{secret}` segment is not read
//!   (operator decision 2026-11-18).
//!
//! - `network = "gitlab"`: the server registers each install's hook at
//!   `POST /api/v1/chat/gitlab/webhook/{install_id}/{secret}`
//!   ([`handle_install_webhook`]), resolved by both, and accepts GitLab
//!   deliveries on no other URL: the one-segment form is refused with the
//!   generic 404 on every deployment (operator decision 2026-11-18), so a
//!   hook registered before the install id was in the URL must be
//!   re-registered.
//!
//! The GitHub route and the GitLab two-segment route are exempt from the
//! tenant middleware (a delivery carries no user credential), and on the
//! real-hosted plane they resolve their install through id-keyed SECURITY
//! DEFINER resolvers (`specs/Hosted-Tenant-Isolation.md` rule 4).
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

use crate::github_inbound::GitHubInboundDispatcher;
use crate::gitlab_inbound::GitLabInboundDispatcher;
use crate::linear_inbound::LinearInboundDispatcher;
use crate::slack_inbound::SlackInboundDispatcher;
use crate::state::AppState;
use crate::whatsapp_inbound::WhatsAppInboundDispatcher;
use crate::zulip_inbound::ZulipInboundDispatcher;
use ah_bot_manager::adapters::github::events as github_events;
use ah_bot_manager::adapters::github::signature as github_sig;
use ah_bot_manager::adapters::gitlab::events as gitlab_events;
use ah_bot_manager::adapters::gitlab::signature as gitlab_sig;
use ah_bot_manager::adapters::linear::events as linear_events;
use ah_bot_manager::adapters::linear::signature as linear_sig;
use ah_bot_manager::adapters::slack::events::{ParsedChatKind, ParsedSlackEvent};
use ah_bot_manager::adapters::slack::{events as slack_events, signature as slack_sig};
use ah_bot_manager::adapters::whatsapp::events as whatsapp_events;
use ah_bot_manager::adapters::whatsapp::signature as whatsapp_sig;
use ah_bot_manager::adapters::zulip::events as zulip_events;
use ah_bot_manager::{
    ChatOrgInstall, GitHubApiClient, GitLabApiClient, LinearApiClient, SlackApiClient, Update,
    WhatsAppApiClient, ZulipApiClient,
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::collections::HashMap;
use std::sync::Arc;

/// The largest webhook body `POST /api/v1/chat/{network}/webhook/{secret}`
/// reads (2 MiB, axum's default request body limit, made explicit). A larger
/// delivery is refused with `413 Payload Too Large` before any handler runs:
/// before the signature check, the delivery record and the badge ledger.
pub const CHAT_WEBHOOK_BODY_LIMIT_BYTES: usize = 2 * 1024 * 1024;

/// Networks the unified webhook handler accepts.
///
/// `gitlab` is not one of them: GitLab deliveries arrive only on the
/// per-install URL [`handle_install_webhook`] serves.
const SUPPORTED_NETWORKS: &[&str] = &[
    "telegram", "slack", "github", "linear", "email", "whatsapp", "zulip",
];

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
        "telegram" => handle_telegram(state, secret, headers, body).await,
        "slack" => handle_slack(state, secret, headers, body).await,
        // The GitHub App's single webhook URL carries a `{secret}` segment
        // fixed at App registration; the delivery is authenticated by the
        // App-level signature and resolved by its signed `installation.id`, so
        // the segment is not read.
        "github" => handle_github(state, headers, body).await,
        "linear" => handle_linear(state, secret, headers, body).await,
        "email" => handle_email(state, secret, headers, body).await,
        "whatsapp" => handle_whatsapp(state, secret, headers, body).await,
        "zulip" => handle_zulip(state, secret, headers, body).await,
        _ => generic_404(),
    }
}

/// `POST /api/v1/chat/{network}/webhook/{install_id}/{secret}`.
///
/// The per-install hook URL the server registers for a GitLab install
/// (`specs/External-Conversation-Routing.md`, "Webhook receivers"; operator
/// decision 2026-11-17, option (a)): the install resolves by its id and its
/// routing secret together, on every deployment, including the real-hosted
/// plane through the id-keyed resolver. Every other network, and an id that is
/// not a number, gets the same generic 404 as an unregistered route.
pub async fn handle_install_webhook(
    State(state): State<AppState>,
    Path((network, install_id, secret)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if network != "gitlab" {
        return generic_404();
    }
    let Ok(install_id) = install_id.parse::<i64>() else {
        return generic_404();
    };
    handle_gitlab(state, install_id, secret, headers, body).await
}

/// The path of the GitLab-facing tenant-exempt webhook route:
/// `/api/v1/chat/gitlab/webhook/{install_id}/{secret}` with a numeric id and a
/// non-empty secret. GitLab deliveries carry no user credential and are
/// authenticated by the handler (the URL pair, then the hook's signature), so
/// the tenant middleware lets exactly this shape through.
pub fn is_gitlab_install_webhook_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/chat/gitlab/webhook/") else {
        return false;
    };
    let mut segments = rest.split('/');
    matches!(
        (segments.next(), segments.next(), segments.next()),
        (Some(id), Some(secret), None)
            if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !secret.is_empty()
    )
}

/// The path of the GitHub App's tenant-exempt webhook route:
/// `/api/v1/chat/github/webhook/{segment}` with one non-empty segment. GitHub
/// deliveries carry no user credential; the handler authenticates each by the
/// App-level `X-Hub-Signature-256` before it reads anything else, so the
/// tenant middleware lets exactly this shape through.
pub fn is_github_app_webhook_path(path: &str) -> bool {
    path.strip_prefix("/api/v1/chat/github/webhook/")
        .is_some_and(|segment| !segment.is_empty() && !segment.contains('/'))
}

/// `GET /api/v1/chat/{network}/webhook/{secret}`.
///
/// Currently used only by Meta's WhatsApp Cloud API webhook
/// verification handshake.  Per Meta's
/// [webhook getting-started guide](https://developers.facebook.com/docs/graph-api/webhooks/getting-started),
/// the platform GETs the configured URL once at registration time with
/// `hub.mode=subscribe`, `hub.challenge=<random>`, and
/// `hub.verify_token=<operator-chosen>`; the handler must respond
/// `200 <hub.challenge>` when the verify token matches the configured
/// value, `403` otherwise.
///
/// All other networks 404 on GET (their webhook handlers only accept
/// POST).
pub async fn handle_webhook_verification(
    State(state): State<AppState>,
    Path((network, secret)): Path<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if network != "whatsapp" {
        return generic_404();
    }
    handle_whatsapp_verification(state, secret, params).await
}

// ---------------------------------------------------------------------------
// Email-Channel M1: no webhook — IMAP-pull only.
// ---------------------------------------------------------------------------
//
// The Email adapter does not accept inbound webhooks in M1.  It runs
// the `MailboxPollLoop` task at server boot (see `server.rs`) and
// consumes IMAP IDLE pushes / Mailpit HTTP-API polls from there.
// M3's relay-mode (SendGrid / Mailgun / Postmark Inbound Parse) will
// expose `POST /api/v1/chat/email/relay-webhook/{secret}` for those
// providers.  This stub returns a defensive 200 with a JSON message
// so external probes don't see the bare path 404.

async fn handle_email(
    _state: AppState,
    _secret: String,
    _headers: HeaderMap,
    _body: Bytes,
) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"message":"email channel uses MailboxPoll (IMAP/HTTP-API) inbound transport, not webhooks; \
            M3 will expose POST /api/v1/chat/email/relay-webhook/{secret} for SendGrid / Mailgun / \
            Postmark relay-mode tenants"}"#,
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Telegram branch (M6 path, body-as-Update reconstructed from raw bytes)
// ---------------------------------------------------------------------------

/// Telegram's per-webhook secret-token header.  Telegram echoes the
/// `secret_token` configured at `setWebhook` time on every delivery so
/// the receiver can authenticate the request body itself (the URL-path
/// secret alone is exposed to any TLS-terminating proxy / access log).
const TELEGRAM_SECRET_TOKEN_HEADER: &str = "x-telegram-bot-api-secret-token";

async fn handle_telegram(
    state: AppState,
    secret: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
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

    // Verify Telegram's secret-token header against the value stamped
    // into `config` at `setWebhook` time.  The URL-path `{secret}`
    // authenticated routing, but it is exposed by any proxy/log; the
    // secret-token header is the real per-delivery authentication.  When
    // the channel has a configured token, a missing or mismatched header
    // is rejected (constant-time compare) BEFORE the Update is delivered.
    if let Some(expected) = row
        .config
        .get(crate::handlers::manager_channels::TELEGRAM_SECRET_TOKEN_KEY)
        .filter(|s| !s.is_empty())
    {
        let provided = headers
            .get(TELEGRAM_SECRET_TOKEN_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_str_eq(provided, expected) {
            tracing::warn!(
                channel_id = %row.id,
                "chat_webhook/telegram: secret-token header missing or mismatched; rejecting"
            );
            return (StatusCode::UNAUTHORIZED, "").into_response();
        }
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

    // Step 5b: block_actions — Slack's interactive-component callback.
    // The M2 DM-button flow posts a "Connect" button carrying a start-
    // token JWT in `value`; clicking it delivers a `block_actions`
    // payload here.  We consume the JWT via the seen-set and write a
    // `chat_user_bindings` row.  Replay is caught at the JTI level.
    if envelope.get("type").and_then(|v| v.as_str()) == Some("block_actions") {
        return handle_slack_block_actions(state, install, envelope).await;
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

    // Slack-Chat M4: Enterprise Grid routing.  The URL-secret lookup
    // identified an install matching this AH app's webhook secret.
    // For Grid events, however, the install that should actually
    // receive the dispatch is the one whose `enterprise_id` matches
    // the envelope.  If no enterprise-level install exists, fall back
    // to the team_id-matched install (or the URL-secret install when
    // neither precedence rule resolves).  Using `find_by_event` here
    // unifies the M1-M3 single-workspace path (enterprise_id is None,
    // team_id matches) with the M4 Grid path (enterprise_id wins).
    let dispatch_install = match state
        .chat_org_installs
        .find_by_event(
            "slack",
            parsed.enterprise_id.as_deref(),
            Some(parsed.team_id.as_str()),
        )
        .await
    {
        Ok(Some(i)) => i,
        Ok(None) => {
            // The event doesn't resolve to any active install; fall
            // back to the URL-secret install so single-workspace
            // smoke tests (which don't seed `enterprise_id`) keep
            // working when `team_id` is empty.
            install.clone()
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/slack: find_by_event failed; falling back to URL-secret install"
            );
            install.clone()
        }
    };

    let Some(dispatcher) = state.slack_dispatcher.clone() else {
        // Signature verified, payload parsed — we accept the event
        // but have no dispatcher to route it.  Return 202 so Slack
        // does NOT retry (200/202 both suppress retry).
        tracing::info!(
            install_id = dispatch_install.id,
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

    let client = resolve_slack_client(&state, &dispatch_install);
    if let Err(err) = dispatch_slack(dispatcher, dispatch_install.clone(), parsed, client).await {
        tracing::warn!(
            install_id = dispatch_install.id,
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

/// Slack-Chat M2 + M3: handle a `block_actions` payload delivered to
/// the Slack webhook.  Recognized action ids:
///
/// - `ah_connect_bind` (M2) — DM-button binding flow.  `value` is a
///   start-token JWT consumed via [`StartTokenSigner::consume`].
/// - `ah_room_bind` (M3) — Flow B in-channel workspace picker.
///   `value` is `<workspace_id>|<picker_id>`; the picker state on
///   `state.chat_picker_state` (keyed by `(channel, user)`) holds the
///   set of reachable workspaces — the value's `workspace_id` MUST
///   match one of them.  Re-checks workspace access at click time per
///   the spec's "Authorization invariant".
///
/// Unmatched action ids are acknowledged with 200 so Slack does not
/// retry.
async fn handle_slack_block_actions(
    state: AppState,
    install: ChatOrgInstall,
    envelope: serde_json::Value,
) -> Response {
    let actions = envelope.get("actions").and_then(|v| v.as_array());
    let Some(actions) = actions else {
        return ok_empty_json();
    };

    let user_id = envelope
        .get("user")
        .and_then(|u| u.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    // M3: the Flow B picker click carries channel id in the envelope's
    // `channel.id` field.
    let channel_id = envelope
        .get("channel")
        .and_then(|c| c.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    for action in actions {
        let Some(action_id) = action.get("action_id").and_then(|v| v.as_str()) else {
            continue;
        };
        if action_id == "ah_room_bind" {
            let _ =
                handle_slack_ah_room_bind(&state, &install, &user_id, &channel_id, action).await;
            continue;
        }
        if action_id != "ah_connect_bind" {
            continue;
        }
        let Some(token) = action.get("value").and_then(|v| v.as_str()) else {
            tracing::warn!(
                install_id = install.id,
                "chat_webhook/slack: ah_connect_bind without value"
            );
            continue;
        };
        let claims = match state.start_token_signer.consume(
            token,
            ah_bot_manager::CHAT_USER_BIND_SCOPE,
            state.start_token_seen.as_ref(),
        ) {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    error = ?err,
                    "chat_webhook/slack: ah_connect_bind token consume failed"
                );
                continue;
            }
        };
        if claims.network != "slack" {
            tracing::warn!(
                install_id = install.id,
                "chat_webhook/slack: token network mismatch ({})",
                claims.network
            );
            continue;
        }

        // Resolve the IM channel via conversations.open so the binding
        // row records a useful platform_chat_id.  Falls back to a
        // synthesized id if the call fails — the binding is still
        // useful for the dispatcher's user → tenant lookup.
        let client = resolve_slack_client(&state, &install);
        let org = crate::slack_inbound::install_to_org(&install);
        let im_channel_id = client
            .conversations_open(&org, &user_id)
            .await
            .unwrap_or_else(|_| format!("D_PLACEHOLDER_{user_id}"));

        if let Err(err) = state
            .background_chat_bindings
            .upsert(
                "slack",
                &user_id,
                &im_channel_id,
                &claims.org_id,
                &claims.ah_user_id,
            )
            .await
        {
            tracing::warn!(
                install_id = install.id,
                error = %err,
                "chat_webhook/slack: chat_bindings.upsert failed"
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
        }
        tracing::info!(
            install_id = install.id,
            slack_user_id = %user_id,
            ah_user_id = %claims.ah_user_id,
            org_id = %claims.org_id,
            "chat_webhook/slack: ah_connect_bind binding created"
        );
    }
    ok_empty_json()
}

/// Slack-Chat M3: handle a click on the Flow B workspace picker
/// (`action_id == "ah_room_bind"`).  The picker state stored at
/// `state.chat_picker_state` was populated by the bare-`/connect`
/// dispatcher path when the user opened the picker; clicking a button
/// here consumes one of those choices.
async fn handle_slack_ah_room_bind(
    state: &AppState,
    install: &ChatOrgInstall,
    user_id: &str,
    channel_id: &str,
    action: &serde_json::Value,
) -> Result<(), ()> {
    let raw_value = action.get("value").and_then(|v| v.as_str()).unwrap_or_default();
    let (workspace_id, _picker_id) = match raw_value.split_once('|') {
        Some((w, p)) => (w.trim().to_string(), p.trim().to_string()),
        None => {
            tracing::warn!(
                install_id = install.id,
                value = %raw_value,
                "chat_webhook/slack: ah_room_bind value missing |<picker_id>"
            );
            return Err(());
        }
    };
    if workspace_id.is_empty() || user_id.is_empty() || channel_id.is_empty() {
        tracing::warn!(
            install_id = install.id,
            "chat_webhook/slack: ah_room_bind missing workspace_id/user_id/channel_id"
        );
        return Err(());
    }

    // Peek the picker state to find the user's pending choices, but
    // we don't have a numbered consume API here — we look up the
    // matching workspace_id manually so the button click survives
    // re-orderings of the underlying choices vector.
    //
    // We need the captured ah_user_id + org_id from the picker
    // entry to write the binding row.  Drain the user's picker via
    // PickerState's internal API:
    let pick = match state.chat_picker_state.consume_by_workspace(
        "slack",
        channel_id,
        user_id,
        &workspace_id,
    ) {
        Some(p) => p,
        None => {
            tracing::warn!(
                install_id = install.id,
                channel_id = %channel_id,
                user_id = %user_id,
                "chat_webhook/slack: ah_room_bind has no pending picker entry"
            );
            // Send the user a polite ephemeral so they know to retry.
            let client = resolve_slack_client(state, install);
            let org = crate::slack_inbound::install_to_org(install);
            let blocks = vec![serde_json::json!({
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": "This picker has expired. Run `/connect` again to pick a workspace.",
                }
            })];
            let _ = client.post_ephemeral(&org, channel_id, user_id, &blocks).await;
            return Err(());
        }
    };

    // Re-check workspace access at consume time (Authorization
    // invariant — mirrors the Flow A path).
    let access_checker: Arc<dyn crate::channel_inbound::WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed =
        match access_checker.has_access(&pick.org_id, &workspace_id, &pick.ah_user_id).await {
            Ok(b) => b,
            Err(err) => {
                tracing::warn!(error = %err, "chat_webhook/slack: workspace access check failed");
                return Err(());
            }
        };
    if !allowed {
        let client = resolve_slack_client(state, install);
        let org = crate::slack_inbound::install_to_org(install);
        let blocks = vec![serde_json::json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": format!(
                    "You no longer have access to workspace `{}`. \
                     Ask a workspace admin to restore your access and try again.",
                    workspace_id
                ),
            }
        })];
        let _ = client.post_ephemeral(&org, channel_id, user_id, &blocks).await;
        return Err(());
    }

    // Insert the binding row.
    if let Err(err) = state
        .background_chat_room_bindings
        .upsert(
            "slack",
            channel_id,
            &pick.org_id,
            &workspace_id,
            &pick.ah_user_id,
        )
        .await
    {
        tracing::warn!(
            install_id = install.id,
            error = %err,
            "chat_webhook/slack: chat_room_bindings.upsert failed"
        );
        return Err(());
    }

    // Confirm via ephemeral so only the clicking user sees the
    // result (channel-wide announcements would spam).
    let client = resolve_slack_client(state, install);
    let org = crate::slack_inbound::install_to_org(install);
    let blocks = vec![serde_json::json!({
        "type": "section",
        "text": {
            "type": "mrkdwn",
            "text": format!("Connected to workspace `{}`.", workspace_id),
        }
    })];
    let _ = client.post_ephemeral(&org, channel_id, user_id, &blocks).await;
    tracing::info!(
        install_id = install.id,
        channel_id = %channel_id,
        workspace_id = %workspace_id,
        ah_user_id = %pick.ah_user_id,
        "chat_webhook/slack: ah_room_bind binding created"
    );
    Ok(())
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

/// Constant-time string comparison.  Used to compare attacker-supplied
/// webhook secrets against the configured value without leaking length
/// or content via timing.
fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// GitHub-Channel M1
// ---------------------------------------------------------------------------

async fn handle_github(state: AppState, headers: HeaderMap, body: Bytes) -> Response {
    // Step 1: verify the App-level signature BEFORE reading anything else
    // (operator decision 2026-11-18; External-Conversation-Routing.md
    // "Webhook receivers"). GitHub delivers every installation's events to the
    // App's single webhook URL, signed with the App's one webhook secret
    // (`ServerConfig::github_webhook_secret`); `verify_signature` compares the
    // HMAC-SHA256 of the raw body in constant time. A server without the App
    // secret configured can verify nothing, so it refuses every delivery.
    // Neither the delivery id, the payload nor any install is read before this
    // check passes, so an unsigned caller learns nothing and writes nothing.
    let sig_header = headers
        .get(github_sig::GITHUB_SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let verified = match state.config.github_webhook_secret.as_deref() {
        Some(app_secret) if !app_secret.is_empty() => {
            github_sig::verify_signature(app_secret.as_bytes(), &body, sig_header)
                .map_err(|err| format!("{err:?}"))
        }
        _ => Err("no App webhook secret is configured".to_string()),
    };
    if let Err(reason) = verified {
        tracing::warn!(
            reason = %reason,
            "chat_webhook/github: App signature verification failed; returning 401"
        );
        return (StatusCode::UNAUTHORIZED, "").into_response();
    }

    // Step 2: the X-GitHub-Delivery header is the canonical idempotency key.
    // Missing header → 400 (we can't dedup without it, and accepting would
    // risk double-dispatch on a retry).
    let delivery_id = match headers
        .get(github_sig::GITHUB_DELIVERY_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            tracing::warn!("chat_webhook/github: missing X-GitHub-Delivery header; returning 400");
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };

    let event_type_header = headers
        .get(github_sig::GITHUB_EVENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(String::from);

    // Step 3: parse the (now authenticated) envelope.  Malformed JSON → 400.
    let envelope: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/github: malformed envelope JSON; returning 400"
            );
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };

    // Step 4: resolve the installs by the signed payload's `installation.id`.
    // The App signature proves the id is GitHub's, which is what lets the
    // real-hosted store resolve it through its id-keyed definer
    // (Hosted-Tenant-Isolation.md rule 4). A delivery without an installation,
    // or for an installation no active install carries, is the generic 404.
    let Some(forge_installation_id) = github_installation_id_from_envelope(&envelope) else {
        tracing::info!("chat_webhook/github: delivery names no installation; returning 404");
        return generic_404();
    };
    let installs =
        match state.chat_org_installs.find_for_github_delivery(forge_installation_id).await {
            Ok(installs) if !installs.is_empty() => installs,
            Ok(_) => {
                tracing::info!(
                    installation_id = forge_installation_id,
                    "chat_webhook/github: no install for the delivery's installation; returning 404"
                );
                return generic_404();
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "chat_webhook/github: install resolution failed; returning 404"
                );
                return generic_404();
            }
        };

    // Operator decision 2026-11-18, "apply in each, rows decide"
    // (External-Conversation-Routing.md "Webhook receivers"): when several
    // organizations' installs link the forge installation, the delivery is
    // processed once per install, each in its own organization's scope, and
    // what each organization holds decides what changes. With one install the
    // answer is that install's; with several, a server error in any of them
    // is answered so GitHub redelivers (the installs that completed see a
    // duplicate: the badge confirmation is idempotent and the conversation
    // half dedupes per install), and otherwise 200.
    if let [install] = installs.as_slice() {
        return handle_github_for_install(
            &state,
            install,
            &delivery_id,
            &delivery_id,
            false,
            forge_installation_id,
            event_type_header.as_deref(),
            &envelope,
            &body,
        )
        .await;
    }
    let mut failure = None;
    for install in &installs {
        // The delivery-id table's key is the delivery id alone, so each
        // install records its own key to keep the redelivery dedupe per
        // install.
        let dedupe_key = format!("{delivery_id}/install/{}", install.id);
        let response = handle_github_for_install(
            &state,
            install,
            &delivery_id,
            &dedupe_key,
            true,
            forge_installation_id,
            event_type_header.as_deref(),
            &envelope,
            &body,
        )
        .await;
        if response.status().is_server_error() && failure.is_none() {
            failure = Some(response);
        }
    }
    failure.unwrap_or_else(ok_empty_json)
}

/// One install's share of a verified GitHub delivery: the badge confirmation,
/// then (on single-database deployments) the delivery dedupe under
/// `dedupe_key`, the management events and the conversation dispatch, all
/// acting on `install` alone. `shared` is set when several organizations'
/// installs link the forge installation: a share then dispatches only for a
/// project binding its own organization holds
/// ([`crate::github_inbound::binding_routes_through`]).
#[allow(clippy::too_many_arguments)]
async fn handle_github_for_install(
    state: &AppState,
    install: &ChatOrgInstall,
    delivery_id: &str,
    dedupe_key: &str,
    shared: bool,
    forge_installation_id: u64,
    event_type_header: Option<&str>,
    envelope: &serde_json::Value,
    body: &Bytes,
) -> Response {
    let state = state.clone();
    let delivery_id = delivery_id.to_string();

    // Public-Telemetry-Badges M3: a verified merged `pull_request` confirms
    // the badge ledger's rows of that request, and nothing else. It runs
    // before the delivery is recorded as seen so a ledger failure (500) is
    // processed again on GitHub's redelivery; a repeat changes nothing.
    // Every other outcome falls through, so the answer does not depend on
    // whether the ledger held the request.
    if let Some(retry) = crate::badge_forge_webhook::apply_verified_delivery(
        &state,
        install,
        ah_rest_api_contract::BadgeForgeKind::Github,
        event_type_header.unwrap_or(""),
        body,
    )
    .await
    {
        return retry;
    }

    // On the real-hosted plane the conversation half of the handler has no
    // store (`chat_webhook_deliveries` and `chat_project_bindings` exist only
    // on single-database deployments), so a verified delivery is acknowledged
    // once the badge confirmation has run (External-Conversation-Routing.md
    // "Hosted storage").
    if state.chat_org_installs.is_request_scoped() {
        tracing::info!(
            install_id = install.id,
            "chat_webhook/github: verified delivery on the real-hosted plane; acknowledged"
        );
        return ok_empty_json();
    }

    // Step 5: INSERT OR IGNORE into chat_webhook_deliveries (AFTER the
    // signature check: the delivery id is attacker-influenced, so recording
    // it first would let an unsigned caller pre-insert a chosen id and
    // suppress a later legitimate delivery).  When the row already exists
    // this is a retry — return 200 immediately.
    match state
        .chat_webhook_deliveries
        .record_if_new(dedupe_key, "github", Some(install.id), event_type_header)
        .await
    {
        Ok(true) => { /* fresh delivery — proceed */ }
        Ok(false) => {
            tracing::info!(
                install_id = install.id,
                delivery_id = %delivery_id,
                "chat_webhook/github: duplicate delivery; returning 200 immediately"
            );
            return ok_empty_json();
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/github: record_if_new failed; surfacing 500 so GitHub retries"
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
        }
    }

    let event_type = event_type_header.unwrap_or("");

    // GitHub-Channel M2: maintenance events (repo.renamed,
    // installation_repositories.*) + M3 (installation.deleted).
    // Handled inline (no dispatcher invocation; no binding lookup).
    if let Some(mgmt) = github_events::parse_management_event(event_type, envelope) {
        handle_github_management_event(&state, install, mgmt).await;
        return ok_empty_json();
    }

    // GitHub-Channel M3: pause-state check.  If the install is
    // currently paused for secondary-rate-limit handling, queue this
    // delivery in-memory so the sweeper can re-dispatch it once the
    // pause window expires.  We still return 200 so GitHub does not
    // retry.
    {
        let now = chrono::Utc::now().timestamp();
        if state.github_pause_state.is_paused(forge_installation_id, now) {
            tracing::info!(
                install_id = install.id,
                installation_id = forge_installation_id,
                delivery_id = %delivery_id,
                "chat_webhook/github: install paused; queuing delivery"
            );
            state.github_pause_state.enqueue(
                forge_installation_id,
                ah_bot_manager::QueuedDelivery {
                    delivery_id: delivery_id.clone(),
                    event_type: event_type.to_string(),
                    body: body.to_vec(),
                    install_id: Some(install.id),
                },
            );
            return ok_empty_json();
        }
    }

    let parsed = match github_events::parse_inbound(event_type, &delivery_id, envelope) {
        Some(p) => p,
        None => {
            // Acknowledge with 200 — events we don't model are not
            // errors; GitHub must not retry.
            return ok_empty_json();
        }
    };

    let client = resolve_github_client(&state, install);

    // GitHub-Channel M2: `/connect <token>` and bare `/connect` are
    // carved out from the binding-lookup path so an unbound repo can
    // still be onboarded.
    if let Some(token) = crate::github_inbound::parse_github_connect_command(&parsed.comment_body) {
        return handle_github_flow_a_token(state.clone(), install.clone(), parsed, &token, client)
            .await;
    }
    if crate::github_inbound::is_bare_github_connect_command(&parsed.comment_body) {
        return handle_github_flow_b_open_picker(state.clone(), install.clone(), parsed, client)
            .await;
    }
    if let Some(n) = crate::github_inbound::parse_github_picker_number(&parsed.comment_body) {
        return handle_github_picker_select(state.clone(), install.clone(), parsed, n, client)
            .await;
    }

    // Step 6: look up the project binding.  Unbound repos are silently
    // dropped at M1 (M2 adds a polite "this repo isn't bound" hint).
    let binding = match state.chat_project_bindings.get_active("github", &parsed.repo_id).await {
        Ok(Some(b)) => Some(b),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(
                install_id = install.id,
                error = %err,
                "chat_webhook/github: chat_project_bindings lookup failed"
            );
            None
        }
    };

    let binding = match binding {
        Some(b) if b.is_active() => Some(b),
        _ => None,
    };

    let Some(binding) = binding else {
        tracing::info!(
            install_id = install.id,
            repo_id = %parsed.repo_id,
            "chat_webhook/github: no active project binding; dropping"
        );
        return ok_empty_json();
    };
    // "Apply in each, rows decide" (External-Conversation-Routing.md
    // "Webhook receivers"): the binding is a row of one organization, so of
    // the installs sharing a forge installation only that organization's
    // dispatches it.
    if !crate::github_inbound::binding_routes_through(&binding, install, shared) {
        tracing::info!(
            install_id = install.id,
            repo_id = %parsed.repo_id,
            "chat_webhook/github: the project binding belongs to another organization \
             linking this installation; dropping this install's share"
        );
        return ok_empty_json();
    }

    let Some(dispatcher) = state.github_dispatcher.clone() else {
        tracing::info!(
            install_id = install.id,
            event_type = %event_type,
            "chat_webhook/github: parsed event with no dispatcher; accepting"
        );
        return (
            StatusCode::ACCEPTED,
            [(header::CONTENT_TYPE, "application/json")],
            "{}",
        )
            .into_response();
    };

    if let Err(err) = dispatch_github(dispatcher, install.clone(), parsed, client).await {
        // M3: when the dispatcher's underlying API call tripped a
        // secondary rate limit, the API client will have recorded a
        // pause-until in `github_pause_state`.  In that case we
        // queue the delivery for retry and 200 the caller (GitHub
        // must not retry — we own the retry policy).
        let now = chrono::Utc::now().timestamp();
        if state.github_pause_state.is_paused(forge_installation_id, now) {
            tracing::info!(
                install_id = install.id,
                installation_id = forge_installation_id,
                delivery_id = %delivery_id,
                "chat_webhook/github: dispatch hit secondary rate limit; queuing delivery for retry"
            );
            state.github_pause_state.enqueue(
                forge_installation_id,
                ah_bot_manager::QueuedDelivery {
                    delivery_id: delivery_id.clone(),
                    event_type: event_type.to_string(),
                    body: body.to_vec(),
                    install_id: Some(install.id),
                },
            );
            return ok_empty_json();
        }
        tracing::warn!(
            install_id = install.id,
            error = %err,
            "chat_webhook/github: dispatcher returned error; surfacing 500"
        );
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    ok_empty_json()
}

/// GitHub-Channel M3: extract `installation.id` from any inbound
/// webhook envelope.  Used by the pause-state check before the event
/// is parsed.
fn github_installation_id_from_envelope(envelope: &serde_json::Value) -> Option<u64> {
    envelope.pointer("/installation/id").and_then(|v| v.as_u64())
}

/// GitHub-Channel M2: handle a maintenance event inline.  These events
/// update the dispatcher's caches but don't trigger an agent
/// invocation.  Failures are logged but do NOT fail the webhook
/// response (GitHub treats `[200, 299]` as success).
async fn handle_github_management_event(
    state: &AppState,
    install: &ChatOrgInstall,
    event: github_events::ParsedGitHubManagementEvent,
) {
    use github_events::ParsedGitHubManagementEvent::*;
    match event {
        RepositoryRenamed {
            repo_id,
            new_full_name,
            ..
        } => {
            if let Err(err) = state
                .chat_project_bindings
                .update_path("github", &repo_id, &new_full_name)
                .await
            {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "chat_webhook/github: repository.renamed update_path failed"
                );
            } else {
                tracing::info!(
                    install_id = install.id,
                    repo_id = %repo_id,
                    new_full_name = %new_full_name,
                    "chat_webhook/github: project binding path updated"
                );
            }
        }
        InstallationRepositoriesAdded {
            repositories_added, ..
        } => {
            // Refresh the install's cached repo allowlist.  We add the
            // newly-accessible repos to the existing list rather than
            // replacing it, since the GitHub event only carries the
            // delta.
            if let Err(err) = update_install_repos_with_delta(
                state,
                install,
                &repositories_added,
                /*add=*/ true,
            )
            .await
            {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "chat_webhook/github: installation_repositories.added cache update failed"
                );
            }
        }
        InstallationRepositoriesRemoved {
            repositories_removed,
            ..
        } => {
            // Revoke any matching project bindings.
            for repo in &repositories_removed {
                let repo_id = repo.id.to_string();
                if let Err(err) =
                    state.chat_project_bindings.revoke_by_project_id("github", &repo_id).await
                {
                    tracing::warn!(
                        install_id = install.id,
                        repo_id = %repo_id,
                        error = %err,
                        "chat_webhook/github: installation_repositories.removed revoke failed"
                    );
                }
            }
            // And refresh the install's cached repo allowlist.
            if let Err(err) = update_install_repos_with_delta(
                state,
                install,
                &repositories_removed,
                /*add=*/ false,
            )
            .await
            {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "chat_webhook/github: installation_repositories.removed cache update failed"
                );
            }
        }
        InstallationDeleted {
            installation_id,
            repositories,
        } => {
            // Revoke the install this share of the delivery was resolved
            // to. Every install linking the installation receives its own
            // share (one per organization), so each linked install is
            // revoked, and the `chat_org_installs.revoked_at` filter then
            // makes future deliveries for the same installation 404.
            if let Err(err) = state.chat_org_installs.revoke(install.id).await {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "chat_webhook/github: installation.deleted revoke failed"
                );
            } else {
                tracing::info!(
                    install_id = install.id,
                    installation_id = installation_id,
                    "chat_webhook/github: installation.deleted; install row revoked"
                );
            }
            // And revoke every project binding for the repos last known
            // to be accessible to this install.
            for repo in &repositories {
                let repo_id = repo.id.to_string();
                if let Err(err) =
                    state.chat_project_bindings.revoke_by_project_id("github", &repo_id).await
                {
                    tracing::warn!(
                        install_id = install.id,
                        repo_id = %repo_id,
                        error = %err,
                        "chat_webhook/github: installation.deleted revoke project_binding failed"
                    );
                }
            }
        }
    }
}

/// Update the install's cached repo allowlist by adding or removing
/// the named repos.  Looks up the install by `installation_id` (the
/// delivery's install is resolved by the same id, so in practice they
/// match — defensive lookup keeps things uniform).
async fn update_install_repos_with_delta(
    state: &AppState,
    install: &ChatOrgInstall,
    delta: &[github_events::GitHubInstallRepoRef],
    add: bool,
) -> anyhow::Result<()> {
    // The install this share of the delivery was resolved to by the payload's
    // installation id; an installation several organizations link updates
    // each linked install in its own share.
    let target = install.clone();

    let mut metadata = target.metadata_json();
    let map = metadata
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("install_metadata is not an object"))?;
    let mut repos: Vec<github_events::GitHubInstallRepoRef> = map
        .get("repos")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();

    if add {
        for r in delta {
            if !repos.iter().any(|existing| existing.id == r.id) {
                repos.push(r.clone());
            }
        }
    } else {
        let drop_ids: std::collections::HashSet<u64> = delta.iter().map(|r| r.id).collect();
        repos.retain(|r| !drop_ids.contains(&r.id));
    }

    map.insert(
        "repos".to_string(),
        serde_json::Value::Array(
            repos.into_iter().map(|r| serde_json::to_value(r).unwrap_or_default()).collect(),
        ),
    );

    state
        .chat_org_installs
        .update_install_metadata(target.id, &metadata)
        .await
        .map_err(|e| anyhow::anyhow!("update_install_metadata: {e}"))?;
    Ok(())
}

/// GitHub-Channel M2: Flow A — consume a `/connect <token>` comment on
/// an issue/PR/discussion and write a project binding.  Replies with a
/// confirmation comment.
async fn handle_github_flow_a_token(
    state: AppState,
    install: ChatOrgInstall,
    event: github_events::ParsedGitHubEvent,
    token: &str,
    client: Arc<dyn GitHubApiClient>,
) -> Response {
    let claims = match state.start_token_signer.consume(
        token,
        ah_bot_manager::CHAT_PROJECT_BIND_SCOPE,
        state.start_token_seen.as_ref(),
    ) {
        Ok(c) => c,
        Err(err) => {
            let body = match err {
                ah_bot_manager::StartTokenError::Replayed => {
                    "This connect link has already been used. Mint a fresh one from the workspace settings.".to_string()
                }
                ah_bot_manager::StartTokenError::Invalid(ref m) if m.to_lowercase().contains("exp") => {
                    "This connect link has expired. Mint a fresh one from the workspace settings.".to_string()
                }
                ah_bot_manager::StartTokenError::ScopeMismatch { .. } => {
                    "This link isn't a project-bind token. Mint a fresh one from the workspace settings.".to_string()
                }
                other => format!("Couldn't activate this link: {other}"),
            };
            let _ = post_github_comment_reply(&client, &install, &event, &body).await;
            return ok_empty_json();
        }
    };
    if claims.network != "github" {
        let _ = post_github_comment_reply(
            &client,
            &install,
            &event,
            "Token network mismatch (expected github).",
        )
        .await;
        return ok_empty_json();
    }

    let workspace_id = match claims.workspace_id.as_deref() {
        Some(ws) if !ws.is_empty() => ws.to_string(),
        _ => {
            let _ = post_github_comment_reply(
                &client,
                &install,
                &event,
                "Token missing workspace_id claim.",
            )
            .await;
            return ok_empty_json();
        }
    };

    // Re-check workspace access.
    let access_checker: Arc<dyn crate::channel_inbound::WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = match access_checker
        .has_access(&claims.org_id, &workspace_id, &claims.ah_user_id)
        .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/github: workspace access check failed");
            let _ = post_github_comment_reply(
                &client,
                &install,
                &event,
                "Workspace access check failed.",
            )
            .await;
            return ok_empty_json();
        }
    };
    if !allowed {
        let _ = post_github_comment_reply(
            &client,
            &install,
            &event,
            &format!(
                "You no longer have access to workspace `{workspace_id}`. \
                 Ask a workspace admin to restore your access and try again."
            ),
        )
        .await;
        return ok_empty_json();
    }

    // Persist the binding.  If a binding already exists for this repo,
    // revoke it first so the new binding supersedes it cleanly.
    let _ = state.chat_project_bindings.revoke("github", &event.repo_id).await;
    let path = format!("{}/{}", event.repo_owner, event.repo_name);
    if let Err(err) = state
        .chat_project_bindings
        .create(ah_bot_manager::CreateProjectBindingParams {
            channel_type: "github".to_string(),
            platform_project_id: event.repo_id.clone(),
            platform_project_path: Some(path),
            org_id: claims.org_id.clone(),
            workspace_id: workspace_id.clone(),
            bound_by_ah_user_id: claims.ah_user_id.clone(),
        })
        .await
    {
        tracing::warn!(error = %err, "chat_webhook/github: chat_project_bindings.create failed");
        let _ =
            post_github_comment_reply(&client, &install, &event, &format!("Failed to bind: {err}"))
                .await;
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    let reply = format!("Repo bound to workspace `{}`.", workspace_id);
    let _ = post_github_comment_reply(&client, &install, &event, &reply).await;
    ok_empty_json()
}

/// GitHub-Channel M2: Flow B — open a workspace picker for the
/// commenter and stash it in [`AppState::chat_picker_state`].
async fn handle_github_flow_b_open_picker(
    state: AppState,
    install: ChatOrgInstall,
    event: github_events::ParsedGitHubEvent,
    client: Arc<dyn GitHubApiClient>,
) -> Response {
    if event.commenter.is_empty() {
        return ok_empty_json();
    }

    // Look up the commenter's user binding.  The dispatcher's
    // `platform_user_id` lookup uses the commenter login (the GitHub
    // adapter binds users by login since the numeric id isn't carried
    // on the comment payload).  We also try the canonical numeric-id
    // fallback by checking both shapes.
    let user_binding =
        match state.background_chat_bindings.get_active("github", &event.commenter).await {
            Ok(Some(b)) if b.is_active() => Some(b),
            Ok(_) => {
                // Also try matching on `platform_chat_id == commenter`
                // (where the OAuth path stored the login).  Look up by
                // scanning the listing for the channel_type — the install's
                // org_id is the authoritative scope here.
                None
            }
            Err(err) => {
                tracing::warn!(error = %err, "chat_webhook/github: chat_bindings lookup failed");
                None
            }
        };
    let Some(binding) = user_binding else {
        let _ = post_github_comment_reply(
            &client,
            &install,
            &event,
            "You need to connect your Agent Harbor account first. \
             Open your AH app and go to Settings → Sign in with GitHub.",
        )
        .await;
        return ok_empty_json();
    };

    // Look up reachable workspaces.
    let lookup: Arc<dyn crate::channel_inbound::WorkspaceListLookup> =
        state.chat_workspace_list.clone().unwrap_or_else(|| {
            Arc::new(crate::channel_inbound::EmptyWorkspaceList)
                as Arc<dyn crate::channel_inbound::WorkspaceListLookup>
        });
    let choices =
        match lookup.list_workspaces(&binding.ah_user_id, "github", &event.commenter).await {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(error = %err, "chat_webhook/github: workspace list lookup failed");
                let _ = post_github_comment_reply(
                    &client,
                    &install,
                    &event,
                    "Workspace lookup failed; try again later.",
                )
                .await;
                return ok_empty_json();
            }
        };

    if choices.is_empty() {
        let _ = post_github_comment_reply(
            &client,
            &install,
            &event,
            "No workspaces available to bind this repo to. \
             Ask a workspace admin to mint a project-token from the AH app \
             and run `/connect <token>` here.",
        )
        .await;
        return ok_empty_json();
    }

    // Use the repo_id as the picker's "channel" key (per the M2 brief,
    // pickers are keyed by `(repo_id, github_user_id)`).
    state.chat_picker_state.insert(
        "github",
        &event.repo_id,
        &event.commenter,
        &binding.ah_user_id,
        &binding.org_id,
        choices.clone(),
    );

    let mut body = String::from("Pick a workspace to bind this repo to:\n");
    for (i, choice) in choices.iter().enumerate() {
        body.push_str(&format!("{}. {}\n", i + 1, choice.display_name));
    }
    body.push_str("\nReply with: /connect <number>");
    let _ = post_github_comment_reply(&client, &install, &event, &body).await;
    ok_empty_json()
}

/// GitHub-Channel M2: Flow B — consume a numeric reply (`/connect 1`
/// or bare `1`) and create the binding.
async fn handle_github_picker_select(
    state: AppState,
    install: ChatOrgInstall,
    event: github_events::ParsedGitHubEvent,
    n: usize,
    client: Arc<dyn GitHubApiClient>,
) -> Response {
    let Some(pick) = state.chat_picker_state.consume("github", &event.repo_id, &event.commenter, n)
    else {
        let _ = post_github_comment_reply(
            &client,
            &install,
            &event,
            "No pending picker for this repo (or invalid number). Run `/connect` first.",
        )
        .await;
        return ok_empty_json();
    };

    // Re-check workspace access.
    let access_checker: Arc<dyn crate::channel_inbound::WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = match access_checker
        .has_access(&pick.org_id, &pick.choice.workspace_id, &pick.ah_user_id)
        .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/github: workspace access check failed");
            return ok_empty_json();
        }
    };
    if !allowed {
        let _ = post_github_comment_reply(
            &client,
            &install,
            &event,
            &format!(
                "You no longer have access to workspace `{}`. \
                 Ask a workspace admin to restore your access and try again.",
                pick.choice.workspace_id
            ),
        )
        .await;
        return ok_empty_json();
    }

    // Persist the binding.
    let _ = state.chat_project_bindings.revoke("github", &event.repo_id).await;
    let path = format!("{}/{}", event.repo_owner, event.repo_name);
    if let Err(err) = state
        .chat_project_bindings
        .create(ah_bot_manager::CreateProjectBindingParams {
            channel_type: "github".to_string(),
            platform_project_id: event.repo_id.clone(),
            platform_project_path: Some(path),
            org_id: pick.org_id.clone(),
            workspace_id: pick.choice.workspace_id.clone(),
            bound_by_ah_user_id: pick.ah_user_id.clone(),
        })
        .await
    {
        tracing::warn!(error = %err, "chat_webhook/github: chat_project_bindings.create failed");
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    let _ = post_github_comment_reply(
        &client,
        &install,
        &event,
        &format!("Repo bound to workspace `{}`.", pick.choice.workspace_id),
    )
    .await;
    ok_empty_json()
}

async fn post_github_comment_reply(
    client: &Arc<dyn GitHubApiClient>,
    install: &ChatOrgInstall,
    event: &github_events::ParsedGitHubEvent,
    body: &str,
) -> anyhow::Result<()> {
    let org = crate::github_inbound::install_to_org(install);
    match event.thread_kind {
        github_events::GitHubThreadKind::Issue | github_events::GitHubThreadKind::PullRequest => {
            client
                .post_issue_comment(
                    &org,
                    &event.repo_owner,
                    &event.repo_name,
                    event.thread_number,
                    body,
                )
                .await
                .map_err(|e| anyhow::anyhow!("post_issue_comment: {e}"))?;
        }
        github_events::GitHubThreadKind::Discussion => {
            if let Some(node_id) = event.discussion_node_id.as_deref() {
                client
                    .post_discussion_comment(&org, node_id, body)
                    .await
                    .map_err(|e| anyhow::anyhow!("post_discussion_comment: {e}"))?;
            }
        }
    }
    Ok(())
}

async fn dispatch_github(
    dispatcher: Arc<dyn GitHubInboundDispatcher>,
    install: ChatOrgInstall,
    event: github_events::ParsedGitHubEvent,
    client: Arc<dyn GitHubApiClient>,
) -> anyhow::Result<()> {
    dispatcher.dispatch(install, event, client).await
}

fn resolve_github_client(state: &AppState, install: &ChatOrgInstall) -> Arc<dyn GitHubApiClient> {
    if let Some(resolver) = state.github_api_per_row.as_ref() {
        return resolver.resolve(install);
    }
    if let Some(client) = state.github_api_client.clone() {
        return client;
    }
    Arc::new(ah_bot_manager::RealGitHubApiClient::new())
}

// ---------------------------------------------------------------------------
// GitLab branch (GitLab-Channel M1)
// ---------------------------------------------------------------------------

/// Return a copy of `install` whose `install_metadata` has its
/// envelope-encrypted OAuth token fields decrypted in place (the
/// plaintext field names the `install_to_org` helpers read are
/// re-populated under the tenant DEK).  Used by the GitLab + Linear
/// dispatch paths so the outbound API client sees usable bearer tokens
/// while the persisted row keeps ciphertext only.  Best-effort: a row
/// with an invalid `org_id` is returned unchanged.
async fn install_with_decrypted_tokens(
    state: &AppState,
    install: &ChatOrgInstall,
) -> ChatOrgInstall {
    let Ok(org_id) = ah_local_db::TenantId::new(&install.org_id) else {
        return install.clone();
    };
    let tenant = ah_local_db::TenantContext::new(org_id);
    let decrypted = crate::oauth_token_crypto::decrypt_metadata_tokens(
        state,
        &tenant,
        &install.metadata_json(),
    )
    .await;
    let mut out = install.clone();
    out.install_metadata = Some(decrypted.to_string());
    out
}

/// A GitLab delivery to `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`
/// (the only GitLab hook URL; see [`handle_install_webhook`]).
async fn handle_gitlab(
    state: AppState,
    install_id: i64,
    secret: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Step 1: dedup BEFORE anything else.  The `webhook-id` header is
    // the canonical idempotency key.  Missing header → 400 (we can't
    // dedup without it, and accepting would risk double-dispatch on a
    // retry).
    let delivery_id =
        match headers.get(gitlab_sig::GITLAB_DELIVERY_HEADER).and_then(|v| v.to_str().ok()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => {
                tracing::warn!("chat_webhook/gitlab: missing webhook-id header; returning 400");
                return (StatusCode::BAD_REQUEST, "").into_response();
            }
        };

    // Step 2: resolve the install from the hook URL by its install id and
    // routing secret together (the URL the server registers; resolvable on
    // the real-hosted plane through the id-keyed definer).
    let install = match state.chat_org_installs.find_for_gitlab_webhook(install_id, &secret).await {
        Ok(Some(i)) => i,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/gitlab: install resolution failed; returning 404"
            );
            return generic_404();
        }
    };

    // Step 3: verify the signature BEFORE the dedup write.  The
    // `webhook-id` delivery key is attacker-influenced, so recording it
    // before verifying would let a caller who only knows the URL secret
    // pre-insert a chosen id and suppress a later legitimate delivery.
    // The tenant configures `signature_scheme = "modern" | "legacy"`
    // per install; "modern" uses the `webhook-signature` header,
    // "legacy" uses `X-Gitlab-Token` (direct shared-secret compare).
    let metadata = install.metadata_json();
    let signing_secret = match metadata.get("signing_secret").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            tracing::warn!(
                install_id = install.id,
                "chat_webhook/gitlab: install_metadata missing signing_secret"
            );
            return generic_404();
        }
    };

    let modern_header =
        headers.get(gitlab_sig::GITLAB_SIGNATURE_HEADER).and_then(|v| v.to_str().ok());
    let legacy_header = headers
        .get(gitlab_sig::GITLAB_LEGACY_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok());
    let now = chrono::Utc::now().timestamp();
    if let Err(err) = gitlab_sig::verify_signature(
        signing_secret.as_bytes(),
        &body,
        modern_header,
        legacy_header,
        now,
    ) {
        tracing::warn!(
            install_id = install.id,
            error = ?err,
            "chat_webhook/gitlab: signature verification failed; returning 401"
        );
        return (StatusCode::UNAUTHORIZED, "").into_response();
    }

    // Public-Telemetry-Badges M3: a verified `merge_request` merge confirms
    // the badge ledger's rows of that request (see the GitHub handler).
    if let Some(retry) = crate::badge_forge_webhook::apply_verified_delivery(
        &state,
        &install,
        ah_rest_api_contract::BadgeForgeKind::Gitlab,
        "",
        &body,
    )
    .await
    {
        return retry;
    }

    // The real-hosted plane has no conversation store (see the GitHub
    // handler): the verified delivery is acknowledged after the confirmation.
    if state.chat_org_installs.is_request_scoped() {
        tracing::info!(
            install_id = install.id,
            "chat_webhook/gitlab: verified delivery on the real-hosted plane; acknowledged"
        );
        return ok_empty_json();
    }

    // Step 4: INSERT OR IGNORE into chat_webhook_deliveries (AFTER the
    // signature check).  When the row already exists this is a retry —
    // return 200 immediately.
    match state
        .chat_webhook_deliveries
        .record_if_new(&delivery_id, "gitlab", Some(install.id), None)
        .await
    {
        Ok(true) => { /* fresh delivery — proceed */ }
        Ok(false) => {
            tracing::info!(
                install_id = install.id,
                delivery_id = %delivery_id,
                "chat_webhook/gitlab: duplicate delivery; returning 200 immediately"
            );
            return ok_empty_json();
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/gitlab: record_if_new failed; surfacing 500 so GitLab retries"
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
        }
    }

    // Signature verified — decrypt the install's envelope-encrypted
    // OAuth tokens so the outbound API client (connect-flow replies +
    // dispatch) sees usable bearer credentials.
    let install = install_with_decrypted_tokens(&state, &install).await;

    // Step 5: parse the envelope.  Malformed JSON → 400.
    let envelope: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/gitlab: malformed envelope JSON; returning 400"
            );
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };

    // GitLab-Channel M2: management events
    // (`object_kind == "project_update"` or `event_name == "project_rename"`)
    // update the binding's display path inline and ack without
    // invoking the agent.  Unknown kinds fall through to the
    // note-parser below.
    if let Some(mgmt) = parse_gitlab_management_event(&envelope) {
        handle_gitlab_management_event(&state, &install, mgmt).await;
        return ok_empty_json();
    }

    let parsed = match gitlab_events::parse_inbound(&delivery_id, &envelope) {
        Some(p) => p,
        None => {
            // Issue Hook / Merge Request Hook / unknown — acknowledge.
            return ok_empty_json();
        }
    };

    let client = resolve_gitlab_client(&state, &install);

    // GitLab-Channel M2: `/connect <token>` (Flow A) and bare
    // `/connect` (Flow B) are channel-level commands consumed here
    // before the regular binding lookup.  Numeric replies after a
    // Flow B picker are also intercepted here.
    if let Some(token) = crate::gitlab_inbound::parse_gitlab_connect_command(&parsed.body) {
        return handle_gitlab_flow_a_token(state.clone(), install.clone(), parsed, &token, client)
            .await;
    }
    if crate::gitlab_inbound::is_bare_gitlab_connect_command(&parsed.body) {
        return handle_gitlab_flow_b_open_picker(state.clone(), install.clone(), parsed, client)
            .await;
    }
    if let Some(n) = crate::gitlab_inbound::parse_gitlab_picker_number(&parsed.body) {
        return handle_gitlab_picker_select(state.clone(), install.clone(), parsed, n, client)
            .await;
    }

    // GitLab-Channel M3: needs_reauth check.  When the install's
    // OAuth refresh has failed (refresh token expired/revoked), queue
    // the delivery in-memory instead of dispatching; the admin's
    // re-OAuth completion drains the queue.  We still return 200 so
    // GitLab does not retry — we own the retry policy.
    if install
        .metadata_json()
        .get("needs_reauth")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        tracing::info!(
            install_id = install.id,
            delivery_id = %delivery_id,
            "chat_webhook/gitlab: install needs_reauth; queuing delivery"
        );
        state.gitlab_reauth_queue.enqueue(
            install.id,
            crate::gitlab_inbound::QueuedGitLabDelivery {
                delivery_id: delivery_id.clone(),
                body: body.to_vec(),
            },
        );
        return ok_empty_json();
    }

    // GitLab-Channel M2: epic routing.  Epics are group-level (no
    // project binding); the dispatcher resolves the workspace via
    // `install_metadata.epic_workspace_id` when the admin opted in,
    // and silently drops otherwise.
    if parsed.thread_kind == gitlab_events::GitLabThreadKind::Epic {
        let metadata = install.metadata_json();
        let epic_workspace_id = metadata
            .get("epic_workspace_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        if epic_workspace_id.is_none() {
            tracing::info!(
                install_id = install.id,
                "chat_webhook/gitlab: epic note with no epic_workspace_id; dropping"
            );
            return ok_empty_json();
        }
        let Some(dispatcher) = state.gitlab_dispatcher.clone() else {
            return (
                StatusCode::ACCEPTED,
                [(header::CONTENT_TYPE, "application/json")],
                "{}",
            )
                .into_response();
        };
        let dispatch_result = dispatch_gitlab(dispatcher, install.clone(), parsed, client).await;
        record_gitlab_dispatch_outcome(&state, install.id, dispatch_result.is_ok()).await;
        if let Err(err) = dispatch_result {
            tracing::warn!(
                install_id = install.id,
                error = %err,
                "chat_webhook/gitlab: epic dispatcher returned error; surfacing 500"
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
        }
        return ok_empty_json();
    }

    // Step 6: look up the project binding.  Unbound projects are
    // silently dropped (the connect flow surfaces a hint only when
    // the comment explicitly says `/connect`).
    let binding = match state
        .chat_project_bindings
        .get_active("gitlab", &parsed.project_id.to_string())
        .await
    {
        Ok(Some(b)) => Some(b),
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(
                install_id = install.id,
                error = %err,
                "chat_webhook/gitlab: chat_project_bindings lookup failed"
            );
            None
        }
    };
    let binding = match binding {
        Some(b) if b.is_active() => Some(b),
        _ => None,
    };
    if binding.is_none() {
        tracing::info!(
            install_id = install.id,
            project_id = parsed.project_id,
            "chat_webhook/gitlab: no active project binding; dropping"
        );
        return ok_empty_json();
    }

    let Some(dispatcher) = state.gitlab_dispatcher.clone() else {
        tracing::info!(
            install_id = install.id,
            "chat_webhook/gitlab: parsed event with no dispatcher; accepting"
        );
        return (
            StatusCode::ACCEPTED,
            [(header::CONTENT_TYPE, "application/json")],
            "{}",
        )
            .into_response();
    };

    let dispatch_result = dispatch_gitlab(dispatcher, install.clone(), parsed, client).await;
    record_gitlab_dispatch_outcome(&state, install.id, dispatch_result.is_ok()).await;
    if let Err(err) = dispatch_result {
        tracing::warn!(
            install_id = install.id,
            error = %err,
            "chat_webhook/gitlab: dispatcher returned error; surfacing 500"
        );
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }
    ok_empty_json()
}

/// GitLab-Channel M3: record the outcome of a webhook dispatch in
/// `install_metadata` so the auto-disable monitoring path can alert
/// the operator before GitLab's own auto-disable (4 / 40 failures)
/// fires.  Failures bump `consecutive_failures`; >= 3 stamps
/// `degraded_at`; >= 30 stamps `permanent_disable_warning_at`.
async fn record_gitlab_dispatch_outcome(state: &AppState, install_id: i64, success: bool) {
    match state
        .chat_org_installs
        .record_webhook_delivery_result(install_id, success)
        .await
    {
        Ok(health) => {
            if !success && health.consecutive_failures >= 30 {
                tracing::warn!(
                    install_id,
                    consecutive_failures = health.consecutive_failures,
                    "chat_webhook/gitlab: webhook approaching GitLab's permanent-disable threshold"
                );
            } else if !success && health.consecutive_failures >= 3 {
                tracing::warn!(
                    install_id,
                    consecutive_failures = health.consecutive_failures,
                    "chat_webhook/gitlab: webhook degraded (>= 3 consecutive failures)"
                );
            }
        }
        Err(err) => {
            tracing::warn!(
                install_id,
                error = %err,
                "chat_webhook/gitlab: record_webhook_delivery_result failed"
            );
        }
    }
}

/// GitLab-Channel M2: management event kinds recognised by the
/// webhook handler.  Mirrors GitHub's `ParsedGitHubManagementEvent`.
#[derive(Debug, Clone)]
enum ParsedGitLabManagementEvent {
    /// `project_update` or `system_hook` + `event_name == "project_rename"`:
    /// the project's `path_with_namespace` changed.  Updates the
    /// matching `chat_project_bindings` row's display path; the
    /// numeric `platform_project_id` is unchanged.
    ProjectRenamed {
        project_id: u64,
        new_path_with_namespace: String,
    },
}

/// GitLab-Channel M2: detect a management event in the inbound
/// envelope.  Recognises both:
/// - `object_kind == "project_update"` (newer system event)
/// - `object_kind == "system_hook"` + `event_name == "project_rename"`
///   (legacy system hook)
fn parse_gitlab_management_event(
    envelope: &serde_json::Value,
) -> Option<ParsedGitLabManagementEvent> {
    let object_kind = envelope.get("object_kind").and_then(|v| v.as_str()).unwrap_or("");
    let event_name = envelope.get("event_name").and_then(|v| v.as_str()).unwrap_or("");

    let is_project_rename = matches!(
        (object_kind, event_name),
        ("project_update", _)
            | ("system_hook", "project_rename")
            | ("system_hook", "project_transfer")
    );
    if !is_project_rename {
        return None;
    }

    // `project_update` carries the renamed project under `project`;
    // `system_hook` carries the same fields at the top level.
    let project_id = envelope
        .pointer("/project/id")
        .or_else(|| envelope.get("project_id"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let new_path = envelope
        .pointer("/project/path_with_namespace")
        .and_then(|v| v.as_str())
        .or_else(|| envelope.get("path_with_namespace").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    if project_id == 0 || new_path.is_empty() {
        return None;
    }
    Some(ParsedGitLabManagementEvent::ProjectRenamed {
        project_id,
        new_path_with_namespace: new_path,
    })
}

/// GitLab-Channel M2: apply a management event.  Failures are logged
/// but do NOT surface as 5xx (we 200 the webhook so GitLab does not
/// retry — the operator-visible alert lives in the install row).
async fn handle_gitlab_management_event(
    state: &AppState,
    install: &ChatOrgInstall,
    event: ParsedGitLabManagementEvent,
) {
    use ParsedGitLabManagementEvent::*;
    match event {
        ProjectRenamed {
            project_id,
            new_path_with_namespace,
        } => {
            if let Err(err) = state
                .chat_project_bindings
                .update_path("gitlab", &project_id.to_string(), &new_path_with_namespace)
                .await
            {
                tracing::warn!(
                    install_id = install.id,
                    project_id = project_id,
                    error = %err,
                    "chat_webhook/gitlab: project_update update_path failed"
                );
            } else {
                tracing::info!(
                    install_id = install.id,
                    project_id = project_id,
                    new_path = %new_path_with_namespace,
                    "chat_webhook/gitlab: project binding path updated"
                );
            }
        }
    }
}

/// GitLab-Channel M2: Flow A — consume a `/connect <token>` note on
/// an issue/MR/epic and write a `chat_project_bindings` row.  Replies
/// with a confirmation note.
async fn handle_gitlab_flow_a_token(
    state: AppState,
    install: ChatOrgInstall,
    event: gitlab_events::ParsedGitLabEvent,
    token: &str,
    client: Arc<dyn GitLabApiClient>,
) -> Response {
    let claims = match state.start_token_signer.consume(
        token,
        ah_bot_manager::CHAT_PROJECT_BIND_SCOPE,
        state.start_token_seen.as_ref(),
    ) {
        Ok(c) => c,
        Err(err) => {
            let body = match err {
                ah_bot_manager::StartTokenError::Replayed => {
                    "This connect link has already been used. Mint a fresh one from the workspace settings.".to_string()
                }
                ah_bot_manager::StartTokenError::Invalid(ref m) if m.to_lowercase().contains("exp") => {
                    "This connect link has expired. Mint a fresh one from the workspace settings.".to_string()
                }
                ah_bot_manager::StartTokenError::ScopeMismatch { .. } => {
                    "This link isn't a project-bind token. Mint a fresh one from the workspace settings.".to_string()
                }
                other => format!("Couldn't activate this link: {other}"),
            };
            let _ = post_gitlab_note_reply(&client, &install, &event, &body).await;
            return ok_empty_json();
        }
    };
    if claims.network != "gitlab" {
        let _ = post_gitlab_note_reply(
            &client,
            &install,
            &event,
            "Token network mismatch (expected gitlab).",
        )
        .await;
        return ok_empty_json();
    }

    let workspace_id = match claims.workspace_id.as_deref() {
        Some(ws) if !ws.is_empty() => ws.to_string(),
        _ => {
            let _ = post_gitlab_note_reply(
                &client,
                &install,
                &event,
                "Token missing workspace_id claim.",
            )
            .await;
            return ok_empty_json();
        }
    };

    // Workspace access re-check at consume time.
    let access_checker: Arc<dyn crate::channel_inbound::WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = match access_checker
        .has_access(&claims.org_id, &workspace_id, &claims.ah_user_id)
        .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/gitlab: workspace access check failed");
            let _ =
                post_gitlab_note_reply(&client, &install, &event, "Workspace access check failed.")
                    .await;
            return ok_empty_json();
        }
    };
    if !allowed {
        let _ = post_gitlab_note_reply(
            &client,
            &install,
            &event,
            &format!(
                "You no longer have access to workspace `{workspace_id}`. \
                 Ask a workspace admin to restore your access and try again."
            ),
        )
        .await;
        return ok_empty_json();
    }

    // Supersede any prior binding for this project, then insert.
    let _ = state
        .chat_project_bindings
        .revoke("gitlab", &event.project_id.to_string())
        .await;
    let project_id_str = event.project_id.to_string();
    if let Err(err) = state
        .chat_project_bindings
        .create(ah_bot_manager::CreateProjectBindingParams {
            channel_type: "gitlab".to_string(),
            platform_project_id: project_id_str,
            platform_project_path: Some(event.project_path.clone()),
            org_id: claims.org_id.clone(),
            workspace_id: workspace_id.clone(),
            bound_by_ah_user_id: claims.ah_user_id.clone(),
        })
        .await
    {
        tracing::warn!(error = %err, "chat_webhook/gitlab: chat_project_bindings.create failed");
        let _ =
            post_gitlab_note_reply(&client, &install, &event, &format!("Failed to bind: {err}"))
                .await;
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    let reply = format!("Repo bound to workspace `{}`.", workspace_id);
    let _ = post_gitlab_note_reply(&client, &install, &event, &reply).await;
    ok_empty_json()
}

/// GitLab-Channel M2: Flow B — open a workspace picker for the
/// commenter.  The commenter is identified by a `chat_user_bindings`
/// row (numeric user id matching `event.commenter_id`).  The picker
/// state stash is keyed by `(project_id, commenter_id)`.
async fn handle_gitlab_flow_b_open_picker(
    state: AppState,
    install: ChatOrgInstall,
    event: gitlab_events::ParsedGitLabEvent,
    client: Arc<dyn GitLabApiClient>,
) -> Response {
    if event.commenter_id == 0 {
        return ok_empty_json();
    }

    let commenter_id_str = event.commenter_id.to_string();
    let user_binding =
        match state.background_chat_bindings.get_active("gitlab", &commenter_id_str).await {
            Ok(Some(b)) if b.is_active() => Some(b),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(error = %err, "chat_webhook/gitlab: chat_bindings lookup failed");
                None
            }
        };
    let Some(binding) = user_binding else {
        let _ = post_gitlab_note_reply(
            &client,
            &install,
            &event,
            "You need to connect your Agent Harbor account first. \
             Open your AH app and go to Settings → Sign in with GitLab.",
        )
        .await;
        return ok_empty_json();
    };

    let lookup: Arc<dyn crate::channel_inbound::WorkspaceListLookup> =
        state.chat_workspace_list.clone().unwrap_or_else(|| {
            Arc::new(crate::channel_inbound::EmptyWorkspaceList)
                as Arc<dyn crate::channel_inbound::WorkspaceListLookup>
        });
    let choices =
        match lookup.list_workspaces(&binding.ah_user_id, "gitlab", &commenter_id_str).await {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(error = %err, "chat_webhook/gitlab: workspace list lookup failed");
                let _ = post_gitlab_note_reply(
                    &client,
                    &install,
                    &event,
                    "Workspace lookup failed; try again later.",
                )
                .await;
                return ok_empty_json();
            }
        };

    if choices.is_empty() {
        let _ = post_gitlab_note_reply(
            &client,
            &install,
            &event,
            "No workspaces available to bind this project to. \
             Ask a workspace admin to mint a project-token from the AH app \
             and run `/connect <token>` here.",
        )
        .await;
        return ok_empty_json();
    }

    let project_id_str = event.project_id.to_string();
    state.chat_picker_state.insert(
        "gitlab",
        &project_id_str,
        &commenter_id_str,
        &binding.ah_user_id,
        &binding.org_id,
        choices.clone(),
    );

    let mut body = String::from("Pick a workspace to bind this project to:\n\n");
    for (i, choice) in choices.iter().enumerate() {
        body.push_str(&format!("{}. {}\n", i + 1, choice.display_name));
    }
    body.push_str("\nReply with: /connect <number>");
    let _ = post_gitlab_note_reply(&client, &install, &event, &body).await;
    ok_empty_json()
}

/// GitLab-Channel M2: Flow B — consume a numeric reply.
async fn handle_gitlab_picker_select(
    state: AppState,
    install: ChatOrgInstall,
    event: gitlab_events::ParsedGitLabEvent,
    n: usize,
    client: Arc<dyn GitLabApiClient>,
) -> Response {
    let commenter_id_str = event.commenter_id.to_string();
    let project_id_str = event.project_id.to_string();
    let Some(pick) =
        state.chat_picker_state.consume("gitlab", &project_id_str, &commenter_id_str, n)
    else {
        let _ = post_gitlab_note_reply(
            &client,
            &install,
            &event,
            "No pending picker for this project (or invalid number). Run `/connect` first.",
        )
        .await;
        return ok_empty_json();
    };

    // Re-check workspace access.
    let access_checker: Arc<dyn crate::channel_inbound::WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = match access_checker
        .has_access(&pick.org_id, &pick.choice.workspace_id, &pick.ah_user_id)
        .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/gitlab: workspace access check failed");
            return ok_empty_json();
        }
    };
    if !allowed {
        let _ = post_gitlab_note_reply(
            &client,
            &install,
            &event,
            &format!(
                "You no longer have access to workspace `{}`. \
                 Ask a workspace admin to restore your access and try again.",
                pick.choice.workspace_id
            ),
        )
        .await;
        return ok_empty_json();
    }

    let _ = state.chat_project_bindings.revoke("gitlab", &project_id_str).await;
    if let Err(err) = state
        .chat_project_bindings
        .create(ah_bot_manager::CreateProjectBindingParams {
            channel_type: "gitlab".to_string(),
            platform_project_id: project_id_str,
            platform_project_path: Some(event.project_path.clone()),
            org_id: pick.org_id.clone(),
            workspace_id: pick.choice.workspace_id.clone(),
            bound_by_ah_user_id: pick.ah_user_id.clone(),
        })
        .await
    {
        tracing::warn!(error = %err, "chat_webhook/gitlab: chat_project_bindings.create failed");
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    let _ = post_gitlab_note_reply(
        &client,
        &install,
        &event,
        &format!("Repo bound to workspace `{}`.", pick.choice.workspace_id),
    )
    .await;
    ok_empty_json()
}

/// Post a top-level note (or discussion-threaded reply when the
/// inbound event carries a `discussion_id`) back on the same issue/
/// MR/epic the inbound came from.
async fn post_gitlab_note_reply(
    client: &Arc<dyn GitLabApiClient>,
    install: &ChatOrgInstall,
    event: &gitlab_events::ParsedGitLabEvent,
    body: &str,
) -> anyhow::Result<()> {
    let org = crate::gitlab_inbound::install_to_org(install);
    let kind: ah_bot_manager::GitLabIssuableKind = event.thread_kind.into();
    let owner_id = match kind {
        ah_bot_manager::GitLabIssuableKind::Epic => event.group_id,
        _ => event.project_id,
    };
    if let Some(discussion_id) = event.discussion_id.as_deref() {
        client
            .post_discussion_note(&org, owner_id, event.thread_iid, discussion_id, body, kind)
            .await
            .map_err(|e| anyhow::anyhow!("post_discussion_note: {e}"))?;
    } else {
        client
            .post_note(&org, owner_id, event.thread_iid, body, kind)
            .await
            .map_err(|e| anyhow::anyhow!("post_note: {e}"))?;
    }
    Ok(())
}

async fn dispatch_gitlab(
    dispatcher: Arc<dyn GitLabInboundDispatcher>,
    install: ChatOrgInstall,
    event: gitlab_events::ParsedGitLabEvent,
    client: Arc<dyn GitLabApiClient>,
) -> anyhow::Result<()> {
    dispatcher.dispatch(install, event, client).await
}

fn resolve_gitlab_client(state: &AppState, install: &ChatOrgInstall) -> Arc<dyn GitLabApiClient> {
    if let Some(resolver) = state.gitlab_api_per_row.as_ref() {
        return resolver.resolve(install);
    }
    if let Some(client) = state.gitlab_api_client.clone() {
        return client;
    }
    Arc::new(ah_bot_manager::RealGitLabApiClient::new())
}

// ---------------------------------------------------------------------------
// Linear branch (Linear-Channel M1)
// ---------------------------------------------------------------------------

async fn handle_linear(
    state: AppState,
    secret: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Step 1: parse the body up front — Linear publishes its
    // idempotency key (`webhookId`) and timestamp inside the JSON
    // body, not as headers.  Malformed body → 400.
    let envelope: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/linear: malformed envelope JSON; returning 400"
            );
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };
    let delivery_id = envelope
        .get("webhookId")
        .and_then(|v| v.as_str())
        .map(String::from)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            // Fall back to a synthetic UUID derived from the
            // timestamp so retries don't accidentally pile up; the
            // upstream signature check still gates whether we accept
            // the event.
            format!(
                "linear-no-webhook-id-{}",
                envelope.get("webhookTimestamp").and_then(|v| v.as_i64()).unwrap_or(0)
            )
        });

    // Step 2: resolve the install by webhook-routing secret.
    let install = match state.chat_org_installs.find_by_webhook_secret("linear", &secret).await {
        Ok(Some(i)) => i,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/linear: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    // Step 3: verify signature BEFORE the dedup write.  The
    // `webhookId` delivery key is attacker-influenced, so recording it
    // before verifying would let a caller who only knows the URL secret
    // pre-insert a chosen id and suppress a later legitimate delivery.
    // Linear signs the raw body with HMAC-SHA256 and publishes the hex
    // digest in `Linear-Signature`.  The webhookTimestamp (ms) in the
    // body gates replay protection.
    let metadata = install.metadata_json();
    let signing_secret = match metadata.get("signing_secret").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            tracing::warn!(
                install_id = install.id,
                "chat_webhook/linear: install_metadata missing signing_secret"
            );
            return generic_404();
        }
    };
    let sig_header = headers
        .get(linear_sig::LINEAR_SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let webhook_ts_ms = envelope.get("webhookTimestamp").and_then(|v| v.as_i64()).unwrap_or(0);
    let now_ms = chrono::Utc::now().timestamp_millis();
    if let Err(err) = linear_sig::verify_signature(
        signing_secret.as_bytes(),
        &body,
        sig_header,
        webhook_ts_ms,
        now_ms,
    ) {
        tracing::warn!(
            install_id = install.id,
            error = ?err,
            "chat_webhook/linear: signature verification failed; returning 401"
        );
        return (StatusCode::UNAUTHORIZED, "").into_response();
    }

    // Step 4: INSERT OR IGNORE into chat_webhook_deliveries (AFTER the
    // signature check).  When the row already exists this is a retry —
    // return 200 immediately so Linear suppresses further retries.
    match state
        .chat_webhook_deliveries
        .record_if_new(&delivery_id, "linear", Some(install.id), None)
        .await
    {
        Ok(true) => { /* fresh delivery — proceed */ }
        Ok(false) => {
            tracing::info!(
                install_id = install.id,
                delivery_id = %delivery_id,
                "chat_webhook/linear: duplicate delivery; returning 200 immediately"
            );
            return ok_empty_json();
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/linear: record_if_new failed; surfacing 500 so Linear retries"
            );
            return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
        }
    }

    // Signature verified — decrypt the install's envelope-encrypted
    // OAuth tokens so the outbound API client sees usable credentials.
    let install = install_with_decrypted_tokens(&state, &install).await;

    // Step 5: parse the typed envelope.  Unknown action / type pairs
    // 200-ack so Linear doesn't retry.
    let parsed = match linear_events::parse_inbound(&envelope) {
        Some(p) => p,
        None => {
            tracing::info!(
                install_id = install.id,
                "chat_webhook/linear: envelope did not parse to a known event; accepting"
            );
            return ok_empty_json();
        }
    };

    let client = resolve_linear_client(&state, &install);

    // Linear-Channel M2: `/connect <token>` and bare `/connect` are
    // carved out from the binding-lookup path so an unbound team can
    // still be onboarded.  Mirrors the GitHub + GitLab flow.
    let comment_body_owned = parsed.comment_body.clone().unwrap_or_default();
    if !comment_body_owned.is_empty() {
        if let Some(token) =
            crate::linear_inbound::parse_linear_connect_command(&comment_body_owned)
        {
            return handle_linear_flow_a_token(
                state.clone(),
                install.clone(),
                parsed,
                &token,
                client,
            )
            .await;
        }
        if crate::linear_inbound::is_bare_linear_connect_command(&comment_body_owned) {
            return handle_linear_flow_b_open_picker(
                state.clone(),
                install.clone(),
                parsed,
                client,
            )
            .await;
        }
        if let Some(n) = crate::linear_inbound::parse_linear_picker_number(&comment_body_owned) {
            return handle_linear_picker_select(state.clone(), install.clone(), parsed, n, client)
                .await;
        }
    }

    // Linear-Channel M3: complexity-budget throttle.  When the rolling
    // window has consumed >= 95 % of the budget for this install, queue
    // the delivery in-memory and 200-ack so Linear suppresses further
    // retries.  The background sweeper drains the queue once the window
    // resets.
    let install_key = install.id.to_string();
    if state.linear_complexity_tracker.is_throttled(&install_key) {
        tracing::info!(
            install_id = install.id,
            delivery_id = %delivery_id,
            pct = state.linear_complexity_tracker.current_pct(&install_key),
            "chat_webhook/linear: install throttled (>= 95 % complexity); queuing delivery"
        );
        state.linear_throttle_queue.enqueue(
            &install_key,
            ah_bot_manager::QueuedLinearDelivery {
                delivery_id: delivery_id.clone(),
                body: body.to_vec(),
            },
        );
        return ok_empty_json();
    }

    let Some(dispatcher) = state.linear_dispatcher.clone() else {
        tracing::info!(
            install_id = install.id,
            "chat_webhook/linear: parsed event with no dispatcher; accepting"
        );
        return (
            StatusCode::ACCEPTED,
            [(header::CONTENT_TYPE, "application/json")],
            "{}",
        )
            .into_response();
    };

    if let Err(err) = dispatch_linear(dispatcher, install.clone(), parsed, client).await {
        tracing::warn!(
            install_id = install.id,
            error = %err,
            "chat_webhook/linear: dispatcher returned error; surfacing 500"
        );
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }
    ok_empty_json()
}

/// Linear-Channel M2: handle `/connect <token>` (Flow A).  Validates
/// the project-bind JWT, re-checks workspace access, inserts a
/// `chat_project_bindings` row with `platform_project_id = team.id`,
/// posts a confirmation comment.
async fn handle_linear_flow_a_token(
    state: AppState,
    install: ChatOrgInstall,
    event: linear_events::ParsedLinearEvent,
    token: &str,
    client: Arc<dyn LinearApiClient>,
) -> Response {
    let claims = match state.start_token_signer.consume(
        token,
        ah_bot_manager::CHAT_PROJECT_BIND_SCOPE,
        state.start_token_seen.as_ref(),
    ) {
        Ok(c) => c,
        Err(err) => {
            let body = match err {
                ah_bot_manager::StartTokenError::Replayed => {
                    "This connect link has already been used. Mint a fresh one from the workspace settings.".to_string()
                }
                ah_bot_manager::StartTokenError::Invalid(ref m) if m.to_lowercase().contains("exp") => {
                    "This connect link has expired. Mint a fresh one from the workspace settings.".to_string()
                }
                ah_bot_manager::StartTokenError::ScopeMismatch { .. } => {
                    "This link isn't a project-bind token. Mint a fresh one from the workspace settings.".to_string()
                }
                other => format!("Couldn't activate this link: {other}"),
            };
            let _ = post_linear_comment_reply(&client, &install, &event, &body).await;
            return ok_empty_json();
        }
    };
    if claims.network != "linear" {
        let _ = post_linear_comment_reply(
            &client,
            &install,
            &event,
            "Token network mismatch (expected linear).",
        )
        .await;
        return ok_empty_json();
    }

    let workspace_id = match claims.workspace_id.as_deref() {
        Some(ws) if !ws.is_empty() => ws.to_string(),
        _ => {
            let _ = post_linear_comment_reply(
                &client,
                &install,
                &event,
                "Token missing workspace_id claim.",
            )
            .await;
            return ok_empty_json();
        }
    };

    // Determine the team_id to bind.  Pull from the parsed event's
    // `team_id` field (sourced from `notification.issue.team.id`); if
    // missing, fall back to `organization_id` (a degraded but
    // non-fatal default).
    let team_id = if !event.team_id.is_empty() {
        event.team_id.clone()
    } else {
        event.organization_id.clone()
    };
    if team_id.is_empty() {
        let _ = post_linear_comment_reply(
            &client,
            &install,
            &event,
            "Couldn't determine the team id from this issue; cannot bind.",
        )
        .await;
        return ok_empty_json();
    }

    // Re-check workspace access.
    let access_checker: Arc<dyn crate::channel_inbound::WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = match access_checker
        .has_access(&claims.org_id, &workspace_id, &claims.ah_user_id)
        .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/linear: workspace access check failed");
            let _ = post_linear_comment_reply(
                &client,
                &install,
                &event,
                "Workspace access check failed.",
            )
            .await;
            return ok_empty_json();
        }
    };
    if !allowed {
        let _ = post_linear_comment_reply(
            &client,
            &install,
            &event,
            &format!(
                "You no longer have access to workspace `{workspace_id}`. \
                 Ask a workspace admin to restore your access and try again."
            ),
        )
        .await;
        return ok_empty_json();
    }

    // Persist the binding.  If a binding already exists for this team,
    // revoke it first so the new binding supersedes it cleanly.
    let _ = state.chat_project_bindings.revoke("linear", &team_id).await;
    if let Err(err) = state
        .chat_project_bindings
        .create(ah_bot_manager::CreateProjectBindingParams {
            channel_type: "linear".to_string(),
            platform_project_id: team_id.clone(),
            platform_project_path: None,
            org_id: claims.org_id.clone(),
            workspace_id: workspace_id.clone(),
            bound_by_ah_user_id: claims.ah_user_id.clone(),
        })
        .await
    {
        tracing::warn!(error = %err, "chat_webhook/linear: chat_project_bindings.create failed");
        let _ =
            post_linear_comment_reply(&client, &install, &event, &format!("Failed to bind: {err}"))
                .await;
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    let reply = format!("Team bound to workspace `{}`.", workspace_id);
    let _ = post_linear_comment_reply(&client, &install, &event, &reply).await;
    ok_empty_json()
}

/// Linear-Channel M2: Flow B — open a workspace picker for the
/// commenter.  Looks up the commenter's user binding, lists reachable
/// workspaces filtered by the user's Linear team memberships
/// (effectively: any workspace the user can mint a binding for),
/// stashes the picker in [`AppState::chat_picker_state`], posts a
/// numbered-list picker reply.
async fn handle_linear_flow_b_open_picker(
    state: AppState,
    install: ChatOrgInstall,
    event: linear_events::ParsedLinearEvent,
    client: Arc<dyn LinearApiClient>,
) -> Response {
    if event.actor_id.is_empty() {
        return ok_empty_json();
    }

    let user_binding =
        match state.background_chat_bindings.get_active("linear", &event.actor_id).await {
            Ok(Some(b)) if b.is_active() => Some(b),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(error = %err, "chat_webhook/linear: chat_bindings lookup failed");
                None
            }
        };
    let Some(binding) = user_binding else {
        let _ = post_linear_comment_reply(
            &client,
            &install,
            &event,
            "You need to connect your Agent Harbor account first. \
             Open your AH app and go to Settings → Sign in with Linear.",
        )
        .await;
        return ok_empty_json();
    };

    let lookup: Arc<dyn crate::channel_inbound::WorkspaceListLookup> =
        state.chat_workspace_list.clone().unwrap_or_else(|| {
            Arc::new(crate::channel_inbound::EmptyWorkspaceList)
                as Arc<dyn crate::channel_inbound::WorkspaceListLookup>
        });
    let choices = match lookup.list_workspaces(&binding.ah_user_id, "linear", &event.actor_id).await
    {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/linear: workspace list lookup failed");
            let _ = post_linear_comment_reply(
                &client,
                &install,
                &event,
                "Workspace lookup failed; try again later.",
            )
            .await;
            return ok_empty_json();
        }
    };

    if choices.is_empty() {
        let _ = post_linear_comment_reply(
            &client,
            &install,
            &event,
            "No workspaces available to bind this team to. \
             Ask a workspace admin to mint a project-token from the AH app \
             and run `/connect <token>` here.",
        )
        .await;
        return ok_empty_json();
    }

    // Use the team_id (or issue_id when team_id is missing) as the
    // picker key alongside the actor_id.
    let picker_key = if !event.team_id.is_empty() {
        event.team_id.clone()
    } else {
        event.issue_id.clone()
    };
    state.chat_picker_state.insert(
        "linear",
        &picker_key,
        &event.actor_id,
        &binding.ah_user_id,
        &binding.org_id,
        choices.clone(),
    );

    let mut body = String::from("Pick a workspace to bind this team to:\n");
    for (i, choice) in choices.iter().enumerate() {
        body.push_str(&format!("{}. {}\n", i + 1, choice.display_name));
    }
    body.push_str("\nReply with: /connect <number>");
    let _ = post_linear_comment_reply(&client, &install, &event, &body).await;
    ok_empty_json()
}

/// Linear-Channel M2: Flow B — consume a numeric reply (`/connect 1`
/// or bare `1`) and create the binding.
async fn handle_linear_picker_select(
    state: AppState,
    install: ChatOrgInstall,
    event: linear_events::ParsedLinearEvent,
    n: usize,
    client: Arc<dyn LinearApiClient>,
) -> Response {
    let picker_key = if !event.team_id.is_empty() {
        event.team_id.clone()
    } else {
        event.issue_id.clone()
    };
    let Some(pick) = state.chat_picker_state.consume("linear", &picker_key, &event.actor_id, n)
    else {
        let _ = post_linear_comment_reply(
            &client,
            &install,
            &event,
            "No pending picker for this team (or invalid number). Run `/connect` first.",
        )
        .await;
        return ok_empty_json();
    };

    // Re-check workspace access.
    let access_checker: Arc<dyn crate::channel_inbound::WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = match access_checker
        .has_access(&pick.org_id, &pick.choice.workspace_id, &pick.ah_user_id)
        .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(error = %err, "chat_webhook/linear: workspace access check failed");
            return ok_empty_json();
        }
    };
    if !allowed {
        let _ = post_linear_comment_reply(
            &client,
            &install,
            &event,
            &format!(
                "You no longer have access to workspace `{}`. \
                 Ask a workspace admin to restore your access and try again.",
                pick.choice.workspace_id
            ),
        )
        .await;
        return ok_empty_json();
    }

    let team_id = if !event.team_id.is_empty() {
        event.team_id.clone()
    } else {
        event.organization_id.clone()
    };
    let _ = state.chat_project_bindings.revoke("linear", &team_id).await;
    if let Err(err) = state
        .chat_project_bindings
        .create(ah_bot_manager::CreateProjectBindingParams {
            channel_type: "linear".to_string(),
            platform_project_id: team_id.clone(),
            platform_project_path: None,
            org_id: pick.org_id.clone(),
            workspace_id: pick.choice.workspace_id.clone(),
            bound_by_ah_user_id: pick.ah_user_id.clone(),
        })
        .await
    {
        tracing::warn!(error = %err, "chat_webhook/linear: chat_project_bindings.create failed");
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    let _ = post_linear_comment_reply(
        &client,
        &install,
        &event,
        &format!("Team bound to workspace `{}`.", pick.choice.workspace_id),
    )
    .await;
    ok_empty_json()
}

/// Post a reply comment on the triggering Linear issue.  Used by the
/// Flow A / Flow B handlers when the binding completes (success or
/// failure).
async fn post_linear_comment_reply(
    client: &Arc<dyn LinearApiClient>,
    install: &ChatOrgInstall,
    event: &linear_events::ParsedLinearEvent,
    body: &str,
) -> anyhow::Result<()> {
    let org = crate::linear_inbound::install_to_org(install);
    let parent_id = event.comment_parent_id.as_deref().or(event.comment_id.as_deref());
    let _ = client
        .post_comment(&org, &event.issue_id, body, parent_id, None)
        .await
        .map_err(|e| anyhow::anyhow!("post_comment: {e}"))?;
    Ok(())
}

async fn dispatch_linear(
    dispatcher: Arc<dyn LinearInboundDispatcher>,
    install: ChatOrgInstall,
    event: linear_events::ParsedLinearEvent,
    client: Arc<dyn LinearApiClient>,
) -> anyhow::Result<()> {
    dispatcher.dispatch(install, event, client).await
}

fn resolve_linear_client(state: &AppState, install: &ChatOrgInstall) -> Arc<dyn LinearApiClient> {
    if let Some(resolver) = state.linear_api_per_row.as_ref() {
        return resolver.resolve(install);
    }
    if let Some(client) = state.linear_api_client.clone() {
        return client;
    }
    Arc::new(ah_bot_manager::RealLinearApiClient::new())
}

// ---------------------------------------------------------------------------
// Slack-Chat M3: slash-command endpoint
// ---------------------------------------------------------------------------

/// `POST /api/v1/chat/slack/slash-commands`.
///
/// Slack POSTs `application/x-www-form-urlencoded` payloads here when a
/// user runs one of the app's registered slash commands (`/agent-harbor`,
/// `/ask`, `/work`, `/status`, `/connect`).  We verify the signature
/// against the install matched by `team_id`, then translate the form
/// payload into a synthetic [`ParsedSlackEvent`] and feed it into the
/// regular dispatch path (same code path as an `event_callback`
/// `app_mention`).
///
/// Returns 200 with an empty JSON body so Slack does not surface a
/// transient error to the user — the dispatcher's outbound
/// `chat.postMessage` carries the actual reply.
pub async fn handle_slack_slash_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Parse the form body first so we can resolve the team and look
    // up the install before signature verification (the signature
    // scheme is install-specific because the signing secret is
    // per-install).
    let form: std::collections::HashMap<String, String> =
        url::form_urlencoded::parse(&body).into_owned().collect();

    let team_id = form.get("team_id").cloned().unwrap_or_default();
    if team_id.is_empty() {
        return (StatusCode::BAD_REQUEST, "").into_response();
    }

    // Look up the install via `(enterprise_id, team_id)` (Slack-Chat M4:
    // Enterprise Grid precedence — org-level installs win over per-
    // workspace installs).  Slack delivers `enterprise_id` as a form
    // field on Grid installs; absence (empty/missing) flows the lookup
    // through the M1-M3 team_id path.
    let enterprise_id = form.get("enterprise_id").filter(|s| !s.is_empty()).cloned();
    let install = match state
        .chat_org_installs
        .find_by_event("slack", enterprise_id.as_deref(), Some(team_id.as_str()))
        .await
    {
        Ok(Some(i)) => i,
        _ => return generic_404(),
    };

    // Verify signature against the install's signing secret.
    let metadata = install.metadata_json();
    let signing_secret = match metadata.get("signing_secret").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return generic_404(),
    };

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
            "chat_webhook/slack/slash: signature verification failed; returning 401"
        );
        return (StatusCode::UNAUTHORIZED, "").into_response();
    }

    // Translate into a synthetic ParsedSlackEvent.  We treat slash
    // commands as `app_mention`-like events because the user
    // explicitly addressed the bot.
    let channel_id = form.get("channel_id").cloned().unwrap_or_default();
    let user_id = form.get("user_id").cloned().unwrap_or_default();
    let command = form.get("command").cloned().unwrap_or_default();
    let text = form.get("text").cloned().unwrap_or_default();
    let channel_name = form.get("channel_name").cloned().unwrap_or_default();
    if channel_id.is_empty() {
        return ok_empty_json();
    }
    // Re-assemble the command text the user typed in the channel so
    // the dispatcher's `/connect <token>` / `/ask <text>` parsing
    // catches it as if it had come through as a message event.
    let composed_text = if text.is_empty() {
        command.clone()
    } else {
        format!("{command} {text}")
    };

    // Infer chat kind: Slack sends `channel_name == "directmessage"`
    // for DMs, `"privategroup"` for private channels, and a name
    // (without a prefix) for public channels.  The channel id's
    // first character is the more authoritative signal.
    let chat_kind = match channel_id.chars().next() {
        Some('D') => ParsedChatKind::Private,
        Some('G') => ParsedChatKind::Group,
        _ => match channel_name.as_str() {
            "directmessage" => ParsedChatKind::Private,
            "privategroup" => ParsedChatKind::Group,
            _ => ParsedChatKind::Channel,
        },
    };

    let now_secs = chrono::Utc::now().timestamp() as u64;
    let synth = ParsedSlackEvent {
        channel: channel_id,
        chat_kind,
        user: user_id,
        ts: format!("{}.{:06}", now_secs, 0),
        thread_ts: None,
        text: composed_text,
        mentions: Vec::new(),
        team_id: team_id.clone(),
        // Slash commands carry `enterprise_id` only on Grid installs;
        // form field name is `enterprise_id`.  Treat empty as None.
        enterprise_id: form.get("enterprise_id").filter(|s| !s.is_empty()).cloned(),
        bot_user_id: metadata.get("bot_user_id").and_then(|v| v.as_str()).map(|s| s.to_string()),
        is_app_mention: true,
        channel_type: ah_bot_manager::adapters::slack::SLACK_CHANNEL_TYPE,
        timestamp: now_secs,
    };

    let Some(dispatcher) = state.slack_dispatcher.clone() else {
        tracing::info!(
            install_id = install.id,
            "chat_webhook/slack/slash: parsed slash command with no dispatcher; accepting"
        );
        return ok_empty_json();
    };

    let client = resolve_slack_client(&state, &install);
    if let Err(err) = dispatcher.dispatch(install.clone(), synth, client).await {
        tracing::warn!(
            install_id = install.id,
            error = %err,
            "chat_webhook/slack/slash: dispatcher returned error"
        );
        // Still 200 — Slack expects the slash endpoint to return 200
        // even when the underlying handler fails; the user sees the
        // outbound chat reply if the dispatcher posted one.
    }
    ok_empty_json()
}

// ---------------------------------------------------------------------------
// WhatsApp-Channel M1
// ---------------------------------------------------------------------------

/// `POST /api/v1/chat/whatsapp/webhook/{secret}`.
///
/// Meta's WhatsApp Cloud API webhook delivery:
///
/// 1. Resolve the install by URL-secret.
/// 2. Verify `X-Hub-Signature-256` against
///    `install_metadata.app_secret` (identical to GitHub's scheme;
///    Meta inherited the header from the original Facebook Graph API
///    design).
/// 3. Walk `entry[].changes[].value.messages[]`.  For each message,
///    INSERT-OR-IGNORE the `wamid` into `chat_webhook_deliveries` —
///    duplicates are dropped without dispatch.
/// 4. Bump the per-recipient session-window tracker.
/// 5. Hand each freshly-deduped message to the dispatcher.
/// 6. 200-acknowledge within 20s (Meta retries on timeout).
async fn handle_whatsapp(
    state: AppState,
    secret: String,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Step 1: resolve the install by URL-secret.
    let install = match state.chat_org_installs.find_by_webhook_secret("whatsapp", &secret).await {
        Ok(Some(i)) => i,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/whatsapp: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    // Step 2: verify HMAC-SHA256 signature against the install's
    // App Secret.
    let metadata = install.metadata_json();
    let app_secret = match metadata.get("app_secret").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => {
            tracing::warn!(
                install_id = install.id,
                "chat_webhook/whatsapp: install_metadata missing app_secret"
            );
            return generic_404();
        }
    };

    let sig_header = headers
        .get(whatsapp_sig::WHATSAPP_SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if let Err(err) = whatsapp_sig::verify_signature(app_secret.as_bytes(), &body, sig_header) {
        tracing::warn!(
            install_id = install.id,
            error = ?err,
            "chat_webhook/whatsapp: signature verification failed; returning 401"
        );
        return (StatusCode::UNAUTHORIZED, "").into_response();
    }

    // Step 3: parse the envelope.  Malformed JSON → 400.
    let envelope: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/whatsapp: malformed envelope JSON; returning 400"
            );
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };

    // Step 4: walk `entry[].changes[].value.messages[]`.  Each message
    // has its own `wamid` — they must be deduped independently because
    // one envelope can carry multiple messages (e.g. when Meta
    // coalesces a burst).
    let parsed_events = whatsapp_events::parse_inbound(&envelope);

    // Step 5: dispatch each freshly-deduped message.
    for parsed in parsed_events {
        // Idempotency: INSERT OR IGNORE keyed on the wamid.  A second
        // delivery with the same wamid (a Meta retry, or a duplicate
        // entry within a coalesced envelope) is dropped.
        let inserted = match state
            .chat_webhook_deliveries
            .record_if_new(
                &parsed.wamid,
                "whatsapp",
                Some(install.id),
                Some("messages"),
            )
            .await
        {
            Ok(b) => b,
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    wamid = %parsed.wamid,
                    error = %err,
                    "chat_webhook/whatsapp: record_if_new failed; skipping message"
                );
                continue;
            }
        };
        if !inserted {
            tracing::info!(
                install_id = install.id,
                wamid = %parsed.wamid,
                "chat_webhook/whatsapp: duplicate wamid; skipping"
            );
            continue;
        }

        // Bump the session-window tracker BEFORE dispatch so the
        // outbound path sees the most-recent inbound timestamp.
        state
            .whatsapp_session_tracker
            .record_inbound(&parsed.sender_phone, parsed.timestamp);

        // M3: if the install is paused due to a prior 429, enqueue
        // this delivery and skip dispatch.  The background sweeper
        // will drain the queue once the pause window elapses.  The
        // wamid has already been recorded in `chat_webhook_deliveries`
        // so Meta's retries are still deduped.
        let now = chrono::Utc::now().timestamp();
        if state.whatsapp_rate_limit.is_paused(install.id, now) {
            tracing::info!(
                install_id = install.id,
                wamid = %parsed.wamid,
                "chat_webhook/whatsapp: install paused (rate-limited); enqueuing delivery"
            );
            state.whatsapp_rate_limit.enqueue(
                install.id,
                ah_bot_manager::QueuedWhatsAppDelivery {
                    install: install.clone(),
                    event: parsed.clone(),
                },
            );
            continue;
        }

        let Some(dispatcher) = state.whatsapp_dispatcher.clone() else {
            tracing::info!(
                install_id = install.id,
                sender = %parsed.sender_phone,
                "chat_webhook/whatsapp: parsed message with no dispatcher; accepting"
            );
            continue;
        };

        let client = resolve_whatsapp_client(&state, &install);
        let install_for_queue = install.clone();
        let parsed_for_queue = parsed.clone();
        if let Err(err) = dispatch_whatsapp(dispatcher, install.clone(), parsed, client).await {
            tracing::warn!(
                install_id = install.id,
                error = %err,
                "chat_webhook/whatsapp: dispatcher returned error; continuing with remaining messages"
            );
            // M3: when the dispatcher returns AND the install ended up
            // paused as a side-effect of a 429, enqueue this delivery
            // so the sweeper can re-dispatch it once the pause lifts.
            // (The dispatcher's session-aware client already recorded
            // the pause-state via `pause_until`.)
            let now2 = chrono::Utc::now().timestamp();
            if state.whatsapp_rate_limit.is_paused(install_for_queue.id, now2) {
                state.whatsapp_rate_limit.enqueue(
                    install_for_queue.id,
                    ah_bot_manager::QueuedWhatsAppDelivery {
                        install: install_for_queue,
                        event: parsed_for_queue,
                    },
                );
            }
            // Do NOT surface 500 — Meta would retry the whole envelope
            // including the messages we already dispatched.  Failed
            // dispatches are recorded in the tracing log; M2 wires a
            // dead-letter queue for retry.
        }
    }

    ok_empty_json()
}

async fn dispatch_whatsapp(
    dispatcher: Arc<dyn WhatsAppInboundDispatcher>,
    install: ChatOrgInstall,
    event: whatsapp_events::ParsedWhatsAppEvent,
    client: Arc<dyn WhatsAppApiClient>,
) -> anyhow::Result<()> {
    dispatcher.dispatch(install, event, client).await
}

fn resolve_whatsapp_client(
    state: &AppState,
    install: &ChatOrgInstall,
) -> Arc<dyn WhatsAppApiClient> {
    if let Some(resolver) = state.whatsapp_api_per_row.as_ref() {
        return resolver.resolve(install);
    }
    // Production fallback — a freshly-constructed RealWhatsAppApiClient
    // for every dispatch.  Cheap (it's a `reqwest::Client` clone) and
    // adapter methods are idempotent w.r.t. construction.
    Arc::new(ah_bot_manager::RealWhatsAppApiClient::new())
}

/// `GET /api/v1/chat/whatsapp/webhook/{secret}` — Meta's webhook
/// verification handshake.  Per Meta's docs, the platform calls this
/// endpoint once at registration time and once whenever the operator
/// re-presses "Verify and Save" on the App dashboard.  The expected
/// behaviour is:
///
/// - Resolve the install by URL-secret.
/// - Compare `hub.verify_token` against the install's configured
///   `install_metadata.verify_token`.
/// - When they match AND `hub.mode == "subscribe"`, respond 200 with
///   the bare `hub.challenge` value as the body.
/// - Otherwise respond 403.
async fn handle_whatsapp_verification(
    state: AppState,
    secret: String,
    params: HashMap<String, String>,
) -> Response {
    let install = match state.chat_org_installs.find_by_webhook_secret("whatsapp", &secret).await {
        Ok(Some(i)) => i,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/whatsapp/verify: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    let metadata = install.metadata_json();
    let expected_token = metadata
        .get("verify_token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_default();

    let mode = params.get("hub.mode").map(String::as_str).unwrap_or("");
    let challenge = params.get("hub.challenge").map(String::as_str).unwrap_or("");
    let supplied_token = params.get("hub.verify_token").map(String::as_str).unwrap_or("");

    if mode != "subscribe" || expected_token.is_empty() || supplied_token != expected_token {
        tracing::warn!(
            install_id = install.id,
            mode = %mode,
            "chat_webhook/whatsapp/verify: mode/verify_token mismatch; returning 403"
        );
        return (StatusCode::FORBIDDEN, "").into_response();
    }

    tracing::info!(
        install_id = install.id,
        "chat_webhook/whatsapp/verify: handshake succeeded; echoing challenge"
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        challenge.to_string(),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Zulip branch (Zulip-Channel M1)
// ---------------------------------------------------------------------------
//
// Zulip's Generic incoming webhook integration POSTs to a URL the tenant
// pastes into AH's manager dashboard.  The URL includes a shared secret
// in the path component (`/api/v1/chat/zulip/webhook/<secret>`) — this
// IS the authentication gate.  Zulip does NOT sign webhook deliveries
// with HMAC, so there's no signature header to verify.  We resolve the
// install by URL-secret, dedup by `message.id` in
// `chat_webhook_deliveries`, parse the envelope, and dispatch via
// `ZulipInboundDispatcher`.

async fn handle_zulip(
    state: AppState,
    secret: String,
    _headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Step 1: resolve the install by URL-secret.  The shared secret in
    // the URL path IS the authentication gate (Zulip's Generic webhook
    // doesn't HMAC).
    let install = match state.chat_org_installs.find_by_webhook_secret("zulip", &secret).await {
        Ok(Some(i)) => i,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/zulip: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    // Step 2: parse the envelope.  Malformed JSON → 400.
    let envelope: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "chat_webhook/zulip: malformed envelope JSON; returning 400"
            );
            return (StatusCode::BAD_REQUEST, "").into_response();
        }
    };

    // Step 3: parse the envelope into ParsedZulipEvent.  Unknown
    // envelope shapes are 200-accepted so Zulip doesn't retry.
    let parsed = match zulip_events::parse_inbound(&envelope) {
        Some(p) => p,
        None => {
            tracing::info!(
                install_id = install.id,
                "chat_webhook/zulip: unparseable envelope; 200-accepting"
            );
            return ok_empty_json();
        }
    };

    // Step 4: idempotency — INSERT OR IGNORE keyed on the Zulip message
    // id.  A second delivery with the same id (a Zulip retry, an
    // operator manually re-posting an envelope) is dropped.
    let delivery_id = parsed.message_id.to_string();
    let inserted = match state
        .chat_webhook_deliveries
        .record_if_new(&delivery_id, "zulip", Some(install.id), Some("message"))
        .await
    {
        Ok(b) => b,
        Err(err) => {
            tracing::warn!(
                install_id = install.id,
                delivery_id = %delivery_id,
                error = %err,
                "chat_webhook/zulip: record_if_new failed; 200-accepting"
            );
            return ok_empty_json();
        }
    };
    if !inserted {
        tracing::info!(
            install_id = install.id,
            delivery_id = %delivery_id,
            "chat_webhook/zulip: duplicate message id; skipping"
        );
        return ok_empty_json();
    }

    // Step 5: dispatch (or 200-accept-without-route when no dispatcher
    // is wired).
    let Some(dispatcher) = state.zulip_dispatcher.clone() else {
        tracing::info!(
            install_id = install.id,
            delivery_id = %delivery_id,
            "chat_webhook/zulip: parsed event with no dispatcher; accepting"
        );
        return ok_empty_json();
    };

    let client = resolve_zulip_client(&state, &install);
    if let Err(err) = dispatch_zulip(dispatcher, install.clone(), parsed, client).await {
        tracing::warn!(
            install_id = install.id,
            error = %err,
            "chat_webhook/zulip: dispatcher returned error; surfacing 500"
        );
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    ok_empty_json()
}

async fn dispatch_zulip(
    dispatcher: Arc<dyn ZulipInboundDispatcher>,
    install: ChatOrgInstall,
    event: zulip_events::ParsedZulipEvent,
    client: Arc<dyn ZulipApiClient>,
) -> anyhow::Result<()> {
    dispatcher.dispatch(install, event, client).await
}

fn resolve_zulip_client(state: &AppState, install: &ChatOrgInstall) -> Arc<dyn ZulipApiClient> {
    if let Some(resolver) = state.zulip_api_per_row.as_ref() {
        return resolver.resolve(install);
    }
    // Production fallback — a freshly-constructed RealZulipApiClient.
    // The install's `platform_base_url` carries the per-realm URL
    // (resolved at call time inside the client).
    Arc::new(ah_bot_manager::RealZulipApiClient::new())
}
