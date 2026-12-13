// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email-Channel M3: relay-mode inbound webhook handler.
//!
//! `POST /api/v1/chat/email/relay-webhook/{secret}` accepts inbound
//! emails posted by SendGrid Inbound Parse / Mailgun Routes / Postmark
//! Inbound stream.  The `{secret}` path component matches the
//! install's `install_metadata.webhook_secret`; the install's
//! `install_metadata.relay_provider` (one of `"sendgrid"`,
//! `"mailgun"`, `"postmark"`) picks the per-provider signature
//! verifier.
//!
//! Authentication (`specs/Communication-Channels.md` § "Inbound
//! authentication"):
//!
//! * The install's relay configuration is read on every request with
//!   `RelayCredentials::from_install_metadata`, which refuses an unknown
//!   provider (`400`) and a missing, empty or weak credential (`503`):
//!   `relay_signing_secret` and `postmark_basic_password` must be at least
//!   16 printable ASCII characters without spaces. The raw metadata values
//!   are never handed to a verifier.
//! * A Mailgun signature covers `timestamp + token`, not the body, so each
//!   verified token is consumed in the server's token store
//!   (`InboundEmailApi::mailgun_replay_cache`): spent for the key that
//!   verified it, in every scope, and charged to the share of the install
//!   row's tenant (`org_id`). A reused token is refused `401`; a full share
//!   `503`.
//! * A message whose DKIM key lookup failed transiently is answered `503`
//!   and not recorded, so the provider's retry is processed.
//! * At start-up, [`log_unusable_relay_installs`] logs every relay install
//!   this webhook would refuse.
//!
//! Downstream the parsed `RawEmail` blob feeds the same dispatcher
//! pipeline as the IMAP-pull path (`dispatch_raw_email`): DKIM verify
//! → DMARC verdict → command parse → agent invocation.
//!
//! The handler also exposes
//! `GET /api/v1/chat/email/quarantine?org_id=...` so an
//! admin-side WebUI (out of scope for M3) can list quarantined
//! messages buffered by the DMARC enforcer.

use ah_bot_manager::adapters::email::relay::sendgrid::{
    SENDGRID_SIGNATURE_HEADER, SENDGRID_TIMESTAMP_HEADER,
};
use ah_bot_manager::adapters::email::relay::{
    MailgunReplayScope, RelayConfigError, RelayCredentials, RelayParseError,
};
use ah_bot_manager::{ChatOrgInstallStore, EMAIL_CHANNEL_TYPE};
use ah_bot_manager::{
    MailgunVerifier, RelayProvider, SendgridVerifier, parse_mailgun_form, parse_postmark_json,
    parse_sendgrid_form,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::email_inbound::{
    DeliveryInProgress, DkimTemporarilyUnavailable, dispatch_raw_email, resolve_email_client,
};
use crate::state::AppState;

/// `POST /api/v1/chat/email/relay-webhook/{secret}`.
pub async fn relay_webhook(
    State(state): State<AppState>,
    Path(secret): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // 1. Resolve the install.
    let install = match state.chat_org_installs.find_by_webhook_secret("email", &secret).await {
        Ok(Some(i)) => i,
        Ok(None) => return generic_404(),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "email_relay: find_by_webhook_secret failed; returning 404"
            );
            return generic_404();
        }
    };

    // 2. The install's relay configuration, validated as a whole: the
    //    provider and its credentials, refused when the relay must not run
    //    with them (an unknown provider; a missing, empty or weak secret).
    //    Every request re-reads the install row, so this is the relay's
    //    start-up check, made before anything in the request is trusted.
    let metadata = install.metadata_json();
    let credentials = match RelayCredentials::from_install_metadata(&metadata) {
        Ok(credentials) => credentials,
        Err(err) => return refuse_relay_config(install.id, &err),
    };

    // 3. Authenticate the request with the provider's scheme, then parse the
    //    body into a raw MIME blob per the provider's payload shape.
    let raw_email = match &credentials {
        RelayCredentials::SigningSecret {
            provider: RelayProvider::Sendgrid,
            secret,
        } => {
            // SendGrid: multipart/form-data + X-Twilio headers.
            let timestamp = headers
                .get(SENDGRID_TIMESTAMP_HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let signature = headers
                .get(SENDGRID_SIGNATURE_HEADER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if let Err(err) =
                SendgridVerifier::verify(secret.as_bytes(), timestamp, &body, signature)
            {
                tracing::warn!(install_id = install.id, error = %err, "email_relay/sendgrid: signature verification failed");
                return (StatusCode::UNAUTHORIZED, "").into_response();
            }
            let parts = match parse_multipart(&headers, &body) {
                Ok(p) => p,
                Err(err) => {
                    tracing::warn!(install_id = install.id, error = %err, "email_relay/sendgrid: multipart parse failed");
                    return (StatusCode::BAD_REQUEST, "malformed multipart").into_response();
                }
            };
            match parse_sendgrid_form(&parts) {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!(install_id = install.id, error = %err, "email_relay/sendgrid: payload parse failed");
                    return (StatusCode::BAD_REQUEST, "malformed payload").into_response();
                }
            }
        }
        RelayCredentials::SigningSecret {
            provider: RelayProvider::Mailgun,
            secret,
        } => {
            let parts = match parse_multipart(&headers, &body) {
                Ok(p) => p,
                Err(err) => {
                    tracing::warn!(install_id = install.id, error = %err, "email_relay/mailgun: multipart parse failed");
                    return (StatusCode::BAD_REQUEST, "malformed multipart").into_response();
                }
            };
            let ts = parts.get("timestamp").cloned().unwrap_or_default();
            let token = parts.get("token").cloned().unwrap_or_default();
            let sig = parts.get("signature").cloned().unwrap_or_default();
            let now = chrono::Utc::now().timestamp();
            // Mailgun signs `timestamp + token` only, not the body, so the
            // token is single use: consumed here, bound to this body, before
            // the payload is used. It is spent for the key that verified it,
            // in every scope. The scope charged is the tenant of the install
            // row this request's URL resolved to — the holder of that key —
            // never a tenant the request names, so one tenant's requests
            // cannot fill another's share.
            let replay = state
                .inbound_email
                .mailgun_replay_cache()
                .scope(MailgunReplayScope::Tenant(&install.org_id));
            if let Err(err) = MailgunVerifier::verify_and_consume(
                secret.as_bytes(),
                &ts,
                &token,
                &sig,
                &body,
                now,
                replay,
            ) {
                tracing::warn!(install_id = install.id, error = %err, "email_relay/mailgun: request refused");
                // A full share is not a replay: refuse it as transient, so
                // Mailgun retries once the tenant's tokens age out.
                let status = match err {
                    RelayParseError::ReplayStoreFull(_) => StatusCode::SERVICE_UNAVAILABLE,
                    _ => StatusCode::UNAUTHORIZED,
                };
                return (status, "").into_response();
            }
            match parse_mailgun_form(&parts) {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!(install_id = install.id, error = %err, "email_relay/mailgun: payload parse failed");
                    return (StatusCode::BAD_REQUEST, "malformed payload").into_response();
                }
            }
        }
        RelayCredentials::Postmark(postmark) => {
            let auth =
                headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).unwrap_or("");
            if let Err(err) = postmark.verify(auth) {
                tracing::warn!(install_id = install.id, error = %err, "email_relay/postmark: auth failed");
                return (StatusCode::UNAUTHORIZED, "").into_response();
            }
            let value: serde_json::Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(err) => {
                    tracing::warn!(install_id = install.id, error = %err, "email_relay/postmark: JSON parse failed");
                    return (StatusCode::BAD_REQUEST, "malformed json").into_response();
                }
            };
            match parse_postmark_json(&value) {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!(install_id = install.id, error = %err, "email_relay/postmark: payload parse failed");
                    return (StatusCode::BAD_REQUEST, "malformed payload").into_response();
                }
            }
        }
        RelayCredentials::SigningSecret {
            provider: RelayProvider::Postmark,
            ..
        } => {
            // `RelayCredentials::from_install_metadata` never pairs Postmark
            // with a signing secret; refuse rather than guess a scheme.
            tracing::warn!(
                install_id = install.id,
                "email_relay: Postmark credentials carried as a signing secret; refusing"
            );
            return (StatusCode::SERVICE_UNAVAILABLE, "").into_response();
        }
    };

    // 4. Resolve the API client + dispatcher; hand off to the shared
    //    dispatch pipeline.
    let Some(dispatcher) = state.email_dispatcher.clone() else {
        tracing::info!(
            install_id = install.id,
            "email_relay: parsed payload but no dispatcher wired; accepting"
        );
        return (
            StatusCode::ACCEPTED,
            [(header::CONTENT_TYPE, "application/json")],
            "{}",
        )
            .into_response();
    };
    let client = match resolve_email_client(state.email_api_per_row.as_ref(), &install) {
        Ok(client) => client,
        Err(err) => {
            tracing::warn!(install_id = install.id, error = %err, "email_relay: no email client");
            return (StatusCode::SERVICE_UNAVAILABLE, "").into_response();
        }
    };
    let deliveries = state.chat_webhook_deliveries.clone();
    // A synthetic UID for the audit trail; the dedup key is the message's
    // own hash (`dispatch_raw_email`).
    let synthetic_uid = synthesize_uid();
    // Claim, dispatch and settle run in a task of their own: a provider that
    // gives up waiting drops this handler, and a dispatch dropped with it
    // would leave its claim pending, so retries would be refused until the
    // claim expired and then dispatched a second time. The task always
    // completes or releases the claim; the answer is its result when the
    // provider is still connected, and the provider's retry finds the
    // settled claim when it is not.
    let dispatch = tokio::spawn(dispatch_raw_email(
        install.clone(),
        client,
        dispatcher,
        deliveries,
        raw_email.raw,
        synthetic_uid,
    ));
    let outcome = match dispatch.await {
        Ok(outcome) => outcome,
        Err(join_err) => Err(anyhow::anyhow!("the dispatch task failed: {join_err}")),
    };
    if let Err(err) = outcome {
        tracing::warn!(install_id = install.id, error = %err, "email_relay: dispatch error");
        // A transient DKIM verdict, or the same delivery still being
        // dispatched, is the provider's to retry; nothing was settled.
        let status = if err.is::<DkimTemporarilyUnavailable>() || err.is::<DeliveryInProgress>() {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        return (status, "").into_response();
    }

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        "{}",
    )
        .into_response()
}

/// `GET /api/v1/chat/email/quarantine?org_id=<id>`.
#[derive(Debug, Clone, Deserialize)]
pub struct QuarantineQuery {
    pub org_id: String,
}

/// Quarantine list response (one entry per message).
#[derive(Debug, Clone, Serialize)]
pub struct QuarantinedEntry {
    pub install_id: i64,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub message_id: String,
    pub reason: String,
    pub quarantined_at: String,
}

/// `GET /api/v1/chat/email/quarantine?org_id=<id>`.
pub async fn list_quarantine(
    State(state): State<AppState>,
    Query(q): Query<QuarantineQuery>,
) -> Json<Vec<QuarantinedEntry>> {
    let store = state.email_quarantine.clone();
    let entries = store.list_for_tenant(&q.org_id).await;
    Json(
        entries
            .into_iter()
            .map(|e| QuarantinedEntry {
                install_id: e.install_id,
                from: e.from,
                to: e.to,
                subject: e.subject,
                message_id: e.message_id,
                reason: e.reason,
                quarantined_at: e.quarantined_at.to_rfc3339(),
            })
            .collect(),
    )
}

/// Generate a synthetic UID for relay-mode dispatch.  The UID is a
/// 32-bit value seeded from the current monotonic instant; the
/// dispatcher only uses it as an audit-trail handle.
fn synthesize_uid() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(0)
        .max(1)
}

/// Minimal multipart/form-data parser.  Accepts UTF-8 form fields
/// and ignores file-content-types beyond the canonical body fields
/// the relay parsers care about.  This is intentionally a hand-rolled
/// parser to avoid pulling in a dedicated multipart dep — the relay
/// providers post a small fixed set of fields.
fn parse_multipart(headers: &HeaderMap, body: &[u8]) -> Result<HashMap<String, String>, String> {
    let ct = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let boundary =
        extract_boundary(ct).ok_or_else(|| format!("missing or malformed boundary in {ct:?}"))?;

    let needle_start = format!("--{boundary}").into_bytes();
    let needle_end = format!("--{boundary}--").into_bytes();
    let mut out: HashMap<String, String> = HashMap::new();

    // Split on the boundary.  We accept both `\r\n--<b>` and bare
    // `--<b>` separators to be tolerant of test-client variations.
    let mut pos = 0;
    while pos < body.len() {
        let start = find_subseq(&body[pos..], &needle_start);
        let start_abs = match start {
            Some(s) => pos + s,
            None => break,
        };
        let after = start_abs + needle_start.len();
        // Trailing `--` marks the end.
        if body[after..].starts_with(b"--") {
            break;
        }
        // Skip the `\r\n` after the boundary.
        let mut hdr_start = after;
        if body[hdr_start..].starts_with(b"\r\n") {
            hdr_start += 2;
        } else if body[hdr_start..].starts_with(b"\n") {
            hdr_start += 1;
        }
        // Find the next boundary.
        let next = find_subseq(&body[hdr_start..], &needle_start);
        let part_end = match next {
            Some(n) => hdr_start + n,
            None => match find_subseq(&body[hdr_start..], &needle_end) {
                Some(n) => hdr_start + n,
                None => body.len(),
            },
        };
        // Trim trailing `\r\n` before the next boundary.
        let mut part_len = part_end - hdr_start;
        if part_len >= 2 && &body[hdr_start + part_len - 2..hdr_start + part_len] == b"\r\n" {
            part_len -= 2;
        } else if part_len >= 1 && body[hdr_start + part_len - 1] == b'\n' {
            part_len -= 1;
        }
        let part = &body[hdr_start..hdr_start + part_len];
        // Split headers from body at the first \r\n\r\n.
        let split = find_subseq(part, b"\r\n\r\n").or_else(|| find_subseq(part, b"\n\n"));
        let (hdrs, val) = match split {
            Some(s) => (&part[..s], &part[s..]),
            None => (part, &[] as &[u8]),
        };
        // Find Content-Disposition: form-data; name="<name>"
        let hdr_str = std::str::from_utf8(hdrs).unwrap_or("");
        let mut name: Option<String> = None;
        for line in hdr_str.split(['\r', '\n']) {
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("content-disposition:") {
                if let Some(idx) = lower.find("name=\"") {
                    let after_name = &line[idx + "name=\"".len()..];
                    if let Some(end) = after_name.find('"') {
                        name = Some(after_name[..end].to_string());
                    }
                }
            }
        }
        // Trim leading separator bytes from val.
        let val = val
            .strip_prefix(b"\r\n\r\n")
            .or_else(|| val.strip_prefix(b"\n\n"))
            .unwrap_or(val);
        if let Some(n) = name {
            let v = String::from_utf8_lossy(val).to_string();
            out.insert(n, v);
        }
        pos = part_end;
    }
    Ok(out)
}

fn extract_boundary(content_type: &str) -> Option<String> {
    for piece in content_type.split(';') {
        let trimmed = piece.trim();
        if let Some(rest) = trimmed.strip_prefix("boundary=") {
            let unq = rest.trim_matches('"');
            return Some(unq.to_string());
        }
    }
    None
}

fn find_subseq(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Refuse a request to an install whose relay configuration the relay must
/// not run with (`err`, which names the provider and the `install_metadata`
/// field, never a value). An unknown provider is the request's `400`, as
/// before; a missing, empty or weak credential is `503`, so the provider
/// keeps the message and retries it while the operator rotates the secret —
/// accepting it would authenticate the request against a key anyone can
/// guess.
fn refuse_relay_config(install_id: i64, err: &RelayConfigError) -> Response {
    tracing::warn!(install_id, error = %err, "email_relay: install relay configuration refused");
    match err {
        RelayConfigError::UnknownProvider => {
            (StatusCode::BAD_REQUEST, "unknown relay provider").into_response()
        }
        RelayConfigError::EmptySecret { .. } | RelayConfigError::InvalidSecret { .. } => {
            (StatusCode::SERVICE_UNAVAILABLE, "").into_response()
        }
    }
}

/// The active Email Channel installs in relay mode whose relay
/// configuration the webhook refuses (`RelayCredentials::from_install_metadata`),
/// with the reason — which names the provider and the `install_metadata`
/// field, never a value. An install is in relay mode when its metadata names
/// a `relay_provider` or a `transport` other than `imap`.
pub async fn unusable_relay_installs(
    installs: &ChatOrgInstallStore,
) -> Result<Vec<(i64, RelayConfigError)>, String> {
    let installs = installs
        .list_active_by_channel_type(EMAIL_CHANNEL_TYPE)
        .await
        .map_err(|e| format!("listing email installs: {e}"))?;
    Ok(installs
        .into_iter()
        .filter_map(|install| {
            let metadata = install.metadata_json();
            let relay_mode = metadata.get("relay_provider").is_some()
                || metadata
                    .get("transport")
                    .and_then(|v| v.as_str())
                    .is_some_and(|transport| !transport.eq_ignore_ascii_case("imap"));
            if !relay_mode {
                return None;
            }
            RelayCredentials::from_install_metadata(&metadata)
                .err()
                .map(|err| (install.id, err))
        })
        .collect())
}

/// Log, at WARN, every relay install whose webhook refuses its requests
/// ([`unusable_relay_installs`]), so an operator finds a weak or missing
/// relay secret at start-up rather than from the provider's retry queue.
/// Called once when the server starts.
pub async fn log_unusable_relay_installs(installs: &ChatOrgInstallStore) {
    match unusable_relay_installs(installs).await {
        Ok(unusable) => {
            for (install_id, err) in unusable {
                tracing::warn!(
                    install_id,
                    error = %err,
                    "email_relay: this install's relay webhook refuses every request until its install_metadata is fixed"
                );
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "email_relay: could not check the relay installs at start-up")
        }
    }
}

fn generic_404() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "application/json")],
        "{}",
    )
        .into_response()
}
