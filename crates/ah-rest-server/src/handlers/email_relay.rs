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
//! Downstream the parsed `RawEmail` blob feeds the same dispatcher
//! pipeline as the IMAP-pull path (`dispatch_raw_email`): DKIM verify
//! → DMARC verdict → command parse → agent invocation.
//!
//! The handler also exposes
//! `GET /api/v1/chat/email/quarantine?tenant_id=...` so an
//! admin-side WebUI (out of scope for M3) can list quarantined
//! messages buffered by the DMARC enforcer.

use std::sync::Arc;

use ah_bot_manager::adapters::email::relay::sendgrid::{
    SENDGRID_SIGNATURE_HEADER, SENDGRID_TIMESTAMP_HEADER,
};
use ah_bot_manager::{
    ChatOrgInstall, EmailApiClient, MailgunVerifier, PostmarkAuth, RelayProvider,
    SendgridVerifier, parse_mailgun_form, parse_postmark_json, parse_sendgrid_form,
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

use crate::email_inbound::dispatch_raw_email;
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

    // 2. Determine the relay provider.
    let metadata = install.metadata_json();
    let provider_raw = metadata
        .get("relay_provider")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let provider = match RelayProvider::parse(provider_raw) {
        Some(p) => p,
        None => {
            tracing::warn!(
                install_id = install.id,
                provider = %provider_raw,
                "email_relay: install_metadata.relay_provider unknown / unset"
            );
            return (StatusCode::BAD_REQUEST, "unknown relay provider").into_response();
        }
    };

    // 3. Verify the per-provider signature.
    let signing_secret = metadata
        .get("relay_signing_secret")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // 4. Parse the body into a raw MIME blob per the provider's
    //    payload shape.
    let raw_email = match provider {
        RelayProvider::Sendgrid => {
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
                SendgridVerifier::verify(signing_secret.as_bytes(), timestamp, &body, signature)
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
        RelayProvider::Mailgun => {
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
            if let Err(err) =
                MailgunVerifier::verify(signing_secret.as_bytes(), &ts, &token, &sig, now)
            {
                tracing::warn!(install_id = install.id, error = %err, "email_relay/mailgun: signature verification failed");
                return (StatusCode::UNAUTHORIZED, "").into_response();
            }
            match parse_mailgun_form(&parts) {
                Ok(r) => r,
                Err(err) => {
                    tracing::warn!(install_id = install.id, error = %err, "email_relay/mailgun: payload parse failed");
                    return (StatusCode::BAD_REQUEST, "malformed payload").into_response();
                }
            }
        }
        RelayProvider::Postmark => {
            let auth = headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let expected_user = metadata
                .get("postmark_basic_user")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let expected_pass = metadata
                .get("postmark_basic_password")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if let Err(err) = PostmarkAuth::verify(auth, expected_user, expected_pass) {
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
    };

    // 5. Resolve the API client + dispatcher; hand off to the shared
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
    let client = resolve_email_client(&state, &install);
    let deliveries = state.chat_webhook_deliveries.clone();
    // Use a synthetic UID derived from the install + Message-ID hash
    // so the dedup table can key against it.  When the Message-ID is
    // present the dedup key uses it directly; the synthetic UID is a
    // monotonic counter scoped to the process — for tests we use a
    // simple instant.
    let synthetic_uid = synthesize_uid();
    let install_clone = install.clone();
    if let Err(err) = dispatch_raw_email(
        install_clone,
        client,
        dispatcher,
        deliveries,
        raw_email.raw,
        synthetic_uid,
    )
    .await
    {
        tracing::warn!(install_id = install.id, error = %err, "email_relay: dispatch error");
        return (StatusCode::INTERNAL_SERVER_ERROR, "").into_response();
    }

    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], "{}").into_response()
}

/// `GET /api/v1/chat/email/quarantine?tenant_id=<id>`.
#[derive(Debug, Clone, Deserialize)]
pub struct QuarantineQuery {
    pub tenant_id: String,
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

/// `GET /api/v1/chat/email/quarantine?tenant_id=<id>`.
pub async fn list_quarantine(
    State(state): State<AppState>,
    Query(q): Query<QuarantineQuery>,
) -> Json<Vec<QuarantinedEntry>> {
    let store = state.email_quarantine.clone();
    let entries = store.list_for_tenant(&q.tenant_id).await;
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

fn resolve_email_client(state: &AppState, install: &ChatOrgInstall) -> Arc<dyn EmailApiClient> {
    if let Some(resolver) = state.email_api_per_row.as_ref() {
        resolver.resolve(install)
    } else {
        // Fall back to the production real client with system DNS.
        // For installs that lack a per-row resolver but still need
        // an outbound SMTP path, the production builder lands here;
        // tests always wire the per-row resolver so this fallback is
        // only relevant in production cutover.
        Arc::new(
            ah_bot_manager::RealEmailApiClient::with_system_dns_resolver()
                .expect("system DNS for relay-mode fallback"),
        )
    }
}

/// Generate a synthetic UID for relay-mode dispatch.  The UID is a
/// 32-bit value seeded from the current monotonic instant; the
/// dispatcher only uses it as an audit-trail handle.
fn synthesize_uid() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_nanos() as u32))
        .unwrap_or(0)
        .max(1)
}

/// Minimal multipart/form-data parser.  Accepts UTF-8 form fields
/// and ignores file-content-types beyond the canonical body fields
/// the relay parsers care about.  This is intentionally a hand-rolled
/// parser to avoid pulling in a dedicated multipart dep — the relay
/// providers post a small fixed set of fields.
fn parse_multipart(
    headers: &HeaderMap,
    body: &[u8],
) -> Result<HashMap<String, String>, String> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let boundary = extract_boundary(ct)
        .ok_or_else(|| format!("missing or malformed boundary in {ct:?}"))?;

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
        let split = find_subseq(part, b"\r\n\r\n")
            .or_else(|| find_subseq(part, b"\n\n"));
        let (hdrs, val) = match split {
            Some(s) => (&part[..s], &part[s..]),
            None => (part, &[] as &[u8]),
        };
        // Find Content-Disposition: form-data; name="<name>"
        let hdr_str = std::str::from_utf8(hdrs).unwrap_or("");
        let mut name: Option<String> = None;
        for line in hdr_str.split(|c| c == '\r' || c == '\n') {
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
    haystack
        .windows(needle.len())
        .position(|w| w == needle)
}

fn generic_404() -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "application/json")],
        "{}",
    )
        .into_response()
}
