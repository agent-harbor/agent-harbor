// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A browser handoff raised by an agent session through the daemon
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person", "From inside a sandbox").
//!
//! Inside an agent sandbox the daemon's database is hidden
//! (`specs/Sensitive-Data-Sources.md` § "The sandbox removes every other
//! path"), so `ah browser` cannot publish a handoff into the notification
//! store itself. It asks the daemon instead, on the session listener, with
//! the session's capability token. This module is the daemon's side of that
//! exchange, kept beside the store so both ends share one wire format (the
//! request and response types below) and the same person-only rules
//! ([`crate::person_answer`]):
//!
//! - **Raise** ([`raise_session_handoff`]): the daemon builds the
//!   notification itself, always person-answered (`answer_by = "person"` in
//!   the creating insert), addressed to the organization's `operator` role,
//!   and records which session raised it ([`RAISED_BY_SESSION_EXTRAS_KEY`]).
//!   The view URL (the handoff's secret) is passed once and is never sent
//!   back to the session.
//! - **The broker's key.** The raise answers with a fresh 256-bit
//!   **broker key**, kept by the `ah browser` process that raised the
//!   handoff (its broker) and stored only as a SHA-256 digest
//!   ([`BROKER_KEY_DIGEST_EXTRAS_KEY`]). Every later call about the handoff
//!   (its status, the remote view's answer, the measurements, withdrawing
//!   it) must present that key and come from the same session
//!   ([`authorize_session_handoff`]). The session's token alone does not do:
//!   the agent that runs `ah browser` holds the same token, and must not be
//!   able to withdraw, answer or rewrite the person's request.
//! - **The remote view's answer** ([`record_remote_view_press`]) also
//!   carries a proof of the view URL ([`remote_view_press_proof`]): only a
//!   holder of the view's token learns of a press, as before.
//! - **Status** ([`wait_session_handoff`]) waits in the store like
//!   [`crate::await_response_in_store`] and returns the answer with the
//!   person's proof (so the broker verifies it against its own copy of the
//!   URL, [`crate::verify_person_answer`]) but without the URL.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::model::{
    ContentFormat, Notification, NotificationKind, NotificationKindMatcher, NotificationRecipient,
    ResponsePayload, Urgency,
};
use crate::person_answer::{
    PersonAnswerVia, REDACTED, VISUAL_HANDOFF_URL_EXTRAS_KEY, record_person_answer,
    requires_person_answer, scrub_person_answer_secret,
};
use crate::request_attention::{AttentionKind, RequestHumanAttentionOpts, build_new_notification};
use crate::router::{
    BasicNotificationRouter, NotificationRouter, RouterError, await_response_in_store,
    retract_open_notification,
};
use crate::sink::SinkRegistry;
use crate::store::{ListNotificationsFilters, NotificationStore, StoreError};

/// The role a browser handoff is addressed to, as the inbox's other
/// operator-facing notifications are.
pub const HANDOFF_RECIPIENT_ROLE: &str = "operator";
/// `payload.extras` key holding a handoff's measurements
/// (`specs/Browser-Automation/Browser-Command.md` § "Measurements").
pub const HANDOFF_EXTRAS_KEY: &str = "handoff";
/// `payload.extras` key naming the agent session that raised the handoff
/// through the daemon. Written by the daemon from the session's token, never
/// from the request body.
pub const RAISED_BY_SESSION_EXTRAS_KEY: &str = "raised_by_session";
/// `payload.extras` key holding the SHA-256 (hex) of the broker key.
pub const BROKER_KEY_DIGEST_EXTRAS_KEY: &str = "broker_key_digest";
/// The header carrying the broker key on the per-handoff calls.
pub const BROKER_KEY_HEADER: &str = "x-ah-handoff-broker-key";

/// Upper bounds, the same as `ah browser` applies to the script's options.
pub const MAX_TITLE_CHARS: usize = 500;
pub const MAX_BODY_CHARS: usize = 20_000;
pub const MAX_EXPIRES_IN_SECS: u32 = 7 * 24 * 60 * 60;
/// Upper bound on a handoff's measurements object, serialized.
pub const MAX_MEASUREMENTS_BYTES: usize = 16 * 1024;
/// Upper bound on a response schema, serialized.
pub const MAX_RESPONSE_SCHEMA_BYTES: usize = 16 * 1024;
/// The longest a status call waits before answering `pending`.
pub const MAX_STATUS_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Domain separator of [`remote_view_press_proof`], distinct from the
/// answer proof's so neither can stand in for the other.
const PRESS_PROOF_DOMAIN: &[u8] = b"ah-remote-view-press-v1\0";

/// The kinds a browser handoff is published as.
pub const HANDOFF_KINDS: [NotificationKind; 4] = [
    NotificationKind::AutomationTwoFactor,
    NotificationKind::AutomationCaptcha,
    NotificationKind::AutomationLoginExpired,
    NotificationKind::AutomationAttention,
];

/// The recipient of every browser handoff of organization `org_id`.
pub fn handoff_recipient(org_id: &str) -> NotificationRecipient {
    NotificationRecipient::Role {
        org_id: org_id.to_string(),
        role: HANDOFF_RECIPIENT_ROLE.to_string(),
    }
}

/// Body of `POST /api/v1/browser-handoffs`: what the script asked for, and
/// the remote view's URL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RaiseSessionHandoff {
    /// The `ah browser` instance the page lives in (the notification's
    /// `source.session_id`).
    pub instance_id: String,
    /// The browser profile, for the inbox's attribution line.
    pub profile: String,
    /// `two_factor`, `captcha`, `login_expired` or `attention`.
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    pub body_format: ContentFormat,
    pub urgency: Urgency,
    pub expect_response: bool,
    #[serde(default)]
    pub response_schema: Option<Value>,
    #[serde(default)]
    pub expires_in_secs: Option<u32>,
    /// The remote view's URL: the handoff's secret.
    pub visual_handoff_url: String,
    /// The handoff's initial measurements (`payload.extras.handoff`).
    pub measurements: Value,
}

/// Answer of `POST /api/v1/browser-handoffs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaisedSessionHandoff {
    pub notification_id: uuid::Uuid,
    /// The broker key (64 hex characters). Returned once; the daemon keeps
    /// only its digest.
    pub broker_key: String,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Answer of `GET /api/v1/browser-handoffs/{id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SessionHandoffStatus {
    /// Nobody answered yet; ask again.
    Pending,
    /// The handoff was answered. `notification` carries the person's answer
    /// proof (`payload.extras.person_answer`) and not the view URL.
    Answered {
        notification: Box<Notification>,
        response: ResponsePayload,
        responded_via_sink: String,
        responded_at: DateTime<Utc>,
    },
    /// It expired with nobody finishing it.
    Timeout,
    /// It failed or was withdrawn, or completed without a recorded answer.
    Cancelled { reason: String },
}

/// The remote view's press, as `ah browser` relays it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteViewChoice {
    Done,
    Decline,
}

/// Body of `POST /api/v1/browser-handoffs/{id}/remote-view-answer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteViewAnswer {
    pub choice: RemoteViewChoice,
    /// [`remote_view_press_proof`] over the handoff's id and view URL.
    pub press_proof: String,
}

/// Body of `POST /api/v1/browser-handoffs/{id}/end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndSessionHandoff {
    /// Withdraw the request if it is still open (the run ended first).
    pub withdraw: bool,
}

/// Answer of `POST /api/v1/browser-handoffs/{id}/end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndedSessionHandoff {
    /// Whether this call withdrew the request.
    pub withdrawn: bool,
}

/// Why a session handoff call was refused.
#[derive(Debug, thiserror::Error)]
pub enum SessionHandoffError {
    /// The request body is not a valid handoff (HTTP 400).
    #[error("{0}")]
    Invalid(String),
    /// No handoff of this id was raised by this session (HTTP 404). A
    /// handoff of another session reads the same, so its existence is not
    /// disclosed.
    #[error("no handoff {0} raised by this session")]
    NotFound(uuid::Uuid),
    /// The broker key is missing or wrong (HTTP 403).
    #[error("the handoff's broker key is missing or wrong")]
    BrokerKey,
    /// The remote view's press proof does not match (HTTP 403).
    #[error("the remote view's press does not carry this handoff's proof")]
    PressProof,
    /// The handoff already ended (HTTP 409).
    #[error("the handoff already ended")]
    Ended,
    #[error(transparent)]
    Router(#[from] RouterError),
}

impl From<StoreError> for SessionHandoffError {
    fn from(error: StoreError) -> Self {
        Self::Router(RouterError::Store(error))
    }
}

/// The SHA-256 (hex) of `secret`.
fn digest_hex(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

/// Constant-time equality of two strings.
fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The proof that relays a remote-view press of handoff `id` whose view URL
/// is `secret`: the hex SHA-256 of a domain separator, the id and the URL.
/// Only a holder of the URL (the view's token) can compute it.
pub fn remote_view_press_proof(id: uuid::Uuid, secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PRESS_PROOF_DOMAIN);
    hasher.update(id.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}

/// Whether `url` is a remote view's URL as the Electron host serves one:
/// `http://127.0.0.1:<port>/handoff/<64 hex>[/…]` (`remote-view.ts`), with no
/// credentials, query or fragment. Anything else is refused, so a session
/// cannot put a link to another host in front of the person. This checks the
/// shape only: the daemon does not know which loopback port a view serves,
/// so a session listening on a loopback port itself can name its own page
/// (`issues/2026-11-14-a-session-can-raise-a-handoff-whose-view-is-its-own-loopback-server.org`).
pub fn is_remote_view_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let token_ok = parsed
        .path()
        .strip_prefix("/handoff/")
        .map(|rest| rest.split('/').next().unwrap_or_default())
        .is_some_and(|token| token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    parsed.scheme() == "http"
        && parsed.host_str() == Some("127.0.0.1")
        && parsed.port().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && token_ok
}

fn attention_kind(kind: &str) -> Result<AttentionKind, SessionHandoffError> {
    match kind {
        "two_factor" => Ok(AttentionKind::TwoFactor),
        "captcha" => Ok(AttentionKind::Captcha),
        "login_expired" => Ok(AttentionKind::LoginExpired),
        "attention" => Ok(AttentionKind::Attention),
        other => Err(SessionHandoffError::Invalid(format!(
            "kind must be one of two_factor, captcha, login_expired, attention (got {other:?})"
        ))),
    }
}

fn check_measurements(value: &Value) -> Result<(), SessionHandoffError> {
    if !value.is_object() {
        return Err(SessionHandoffError::Invalid(
            "measurements must be an object".to_string(),
        ));
    }
    if serde_json::to_vec(value).map(|bytes| bytes.len()).unwrap_or(usize::MAX)
        > MAX_MEASUREMENTS_BYTES
    {
        return Err(SessionHandoffError::Invalid(format!(
            "measurements are larger than {MAX_MEASUREMENTS_BYTES} bytes"
        )));
    }
    Ok(())
}

/// A short single-line label (the instance id, the profile).
fn check_label(what: &str, value: &str) -> Result<(), SessionHandoffError> {
    if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return Err(SessionHandoffError::Invalid(format!(
            "{what} must be a non-empty single line of at most 128 bytes"
        )));
    }
    Ok(())
}

/// Validate `request` into the options the notification is built from.
fn validated_opts(
    request: &RaiseSessionHandoff,
) -> Result<RequestHumanAttentionOpts, SessionHandoffError> {
    check_label("instance_id", &request.instance_id)?;
    check_label("profile", &request.profile)?;
    let kind = attention_kind(&request.kind)?;
    let title = request.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err(SessionHandoffError::Invalid(format!(
            "title must be a non-empty string of at most {MAX_TITLE_CHARS} characters"
        )));
    }
    if request.body.as_ref().is_some_and(|body| body.chars().count() > MAX_BODY_CHARS) {
        return Err(SessionHandoffError::Invalid(format!(
            "body is longer than {MAX_BODY_CHARS} characters"
        )));
    }
    if request
        .expires_in_secs
        .is_some_and(|secs| !(1..=MAX_EXPIRES_IN_SECS).contains(&secs))
    {
        return Err(SessionHandoffError::Invalid(format!(
            "expires_in_secs must be from 1 to {MAX_EXPIRES_IN_SECS}"
        )));
    }
    if let Some(schema) = &request.response_schema {
        if !schema.is_object()
            || serde_json::to_vec(schema).map(|b| b.len()).unwrap_or(usize::MAX)
                > MAX_RESPONSE_SCHEMA_BYTES
        {
            return Err(SessionHandoffError::Invalid(format!(
                "response_schema must be a JSON Schema object of at most \
                 {MAX_RESPONSE_SCHEMA_BYTES} bytes"
            )));
        }
    }
    if !is_remote_view_url(&request.visual_handoff_url) {
        return Err(SessionHandoffError::Invalid(
            "visual_handoff_url must be a remote view's URL \
             (http://127.0.0.1:<port>/handoff/<token>)"
                .to_string(),
        ));
    }
    check_measurements(&request.measurements)?;
    Ok(RequestHumanAttentionOpts {
        session_id: request.instance_id.clone(),
        script: format!("ah browser run-script (profile {})", request.profile),
        kind,
        title: title.to_string(),
        body: request.body.clone(),
        body_format: request.body_format,
        urgency: request.urgency,
        expect_response: request.expect_response,
        response_schema: request.response_schema.clone(),
        expires_in_secs: request.expires_in_secs,
        visual_handoff_url: Some(request.visual_handoff_url.clone()),
        // Always: a handoff is answered only by the person, whatever the
        // session asked.
        answer_by_person: true,
    })
}

/// Raise `request` for agent session `session_id` through `router`, in the
/// router's organization. The notification is person-answered, names the
/// session and carries the broker key's digest from the insert that creates
/// it.
pub async fn raise_session_handoff(
    router: &BasicNotificationRouter,
    session_id: &str,
    request: RaiseSessionHandoff,
) -> Result<RaisedSessionHandoff, SessionHandoffError> {
    use rand::RngCore as _;

    if session_id.is_empty() {
        return Err(SessionHandoffError::Invalid(
            "the raising session has no id".to_string(),
        ));
    }
    let opts = validated_opts(&request)?;
    let mut key_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key_bytes);
    let broker_key = hex::encode(key_bytes);

    let mut body = build_new_notification(&handoff_recipient(router.org_id()), &opts);
    body.expect_response = true;
    if body.expires_at.is_none() {
        body.expires_at = Utc::now().checked_add_signed(
            chrono::Duration::from_std(crate::router::DEFAULT_AWAIT_TIMEOUT)
                .unwrap_or_else(|_| chrono::Duration::seconds(300)),
        );
    }
    if let Some(extras) = body.payload.extras.as_object_mut() {
        extras.insert(
            RAISED_BY_SESSION_EXTRAS_KEY.to_string(),
            Value::String(session_id.to_string()),
        );
        extras.insert(
            BROKER_KEY_DIGEST_EXTRAS_KEY.to_string(),
            Value::String(digest_hex(&broker_key)),
        );
        extras.insert(HANDOFF_EXTRAS_KEY.to_string(), request.measurements);
    }
    let expires_at = body.expires_at;
    let notification = router.publish(body).await?;
    tracing::info!(
        target: "ah_audit",
        event = "session_handoff_raised",
        notification_id = %notification.id,
        session_id,
        "an agent session raised a browser handoff through the daemon"
    );
    Ok(RaisedSessionHandoff {
        notification_id: notification.id,
        broker_key,
        expires_at,
    })
}

/// Load handoff `id` of organization `org_id` for its broker: the handoff
/// must have been raised through the daemon by `session_id`, and
/// `broker_key` must be its key. Every refusal is audited.
pub async fn authorize_session_handoff(
    store: &NotificationStore,
    org_id: &str,
    id: uuid::Uuid,
    session_id: &str,
    broker_key: Option<&str>,
) -> Result<Notification, SessionHandoffError> {
    let refuse = |reason: &str| {
        tracing::warn!(
            target: "ah_audit",
            event = "session_handoff_refused",
            notification_id = %id,
            session_id,
            reason,
            "refused a call about a browser handoff"
        );
    };
    let Some(notification) = store.get_notification(org_id, id).await? else {
        refuse("not found");
        return Err(SessionHandoffError::NotFound(id));
    };
    let extras = &notification.payload.extras;
    let raised_by = extras.get(RAISED_BY_SESSION_EXTRAS_KEY).and_then(Value::as_str);
    if !requires_person_answer(&notification) || raised_by != Some(session_id) {
        refuse("not raised by this session");
        return Err(SessionHandoffError::NotFound(id));
    }
    let stored = extras.get(BROKER_KEY_DIGEST_EXTRAS_KEY).and_then(Value::as_str);
    let presented = broker_key.map(str::trim).filter(|key| !key.is_empty());
    match (stored, presented) {
        (Some(stored), Some(presented)) if constant_time_eq(stored, &digest_hex(presented)) => {
            Ok(notification)
        }
        _ => {
            refuse("broker key missing or wrong");
            Err(SessionHandoffError::BrokerKey)
        }
    }
}

/// `notification` as its broker may read it: the view URL and the broker
/// key's digest removed, the person's answer proof kept.
pub fn notification_for_broker(mut notification: Notification) -> Notification {
    if let Some(extras) = notification.payload.extras.as_object_mut() {
        if extras.contains_key(VISUAL_HANDOFF_URL_EXTRAS_KEY) {
            extras.insert(
                VISUAL_HANDOFF_URL_EXTRAS_KEY.to_string(),
                Value::String(REDACTED.to_string()),
            );
        }
        extras.remove(BROKER_KEY_DIGEST_EXTRAS_KEY);
    }
    notification
}

/// Wait up to `max_wait` (at most [`MAX_STATUS_WAIT`]) for handoff
/// `notification` to end, re-reading the store every `poll_interval`, and
/// say how it stands. The handoff's own deadline is enforced as
/// [`await_response_in_store`] does (the row is marked `Expired`).
pub async fn wait_session_handoff(
    store: &NotificationStore,
    org_id: &str,
    notification: &Notification,
    max_wait: std::time::Duration,
    poll_interval: std::time::Duration,
) -> Result<SessionHandoffStatus, SessionHandoffError> {
    let wait = await_response_in_store(
        store,
        org_id,
        notification.id,
        notification.expires_at,
        poll_interval,
    );
    match tokio::time::timeout(max_wait.min(MAX_STATUS_WAIT), wait).await {
        Err(_) => Ok(SessionHandoffStatus::Pending),
        Ok(Ok(resolved)) => Ok(SessionHandoffStatus::Answered {
            notification: Box::new(notification_for_broker(resolved.notification)),
            response: resolved.response,
            responded_via_sink: resolved.responded_via_sink,
            responded_at: resolved.responded_at,
        }),
        Ok(Err(RouterError::Timeout(_))) => Ok(SessionHandoffStatus::Timeout),
        Ok(Err(RouterError::Cancelled(reason))) => Ok(SessionHandoffStatus::Cancelled { reason }),
        Ok(Err(error)) => Err(error.into()),
    }
}

/// Record the remote view's press on handoff `notification` as the person's
/// answer, once `answer.press_proof` matches the view URL the store holds.
pub async fn record_remote_view_press(
    store: &NotificationStore,
    registry: &SinkRegistry,
    org_id: &str,
    notification: &Notification,
    answer: &RemoteViewAnswer,
) -> Result<(), SessionHandoffError> {
    if notification.state.is_terminal() {
        return Err(SessionHandoffError::Ended);
    }
    let secret = notification
        .payload
        .extras
        .get(VISUAL_HANDOFF_URL_EXTRAS_KEY)
        .and_then(Value::as_str)
        .filter(|secret| !secret.is_empty() && *secret != REDACTED)
        .ok_or(SessionHandoffError::Ended)?;
    if !constant_time_eq(
        &answer.press_proof,
        &remote_view_press_proof(notification.id, secret),
    ) {
        tracing::warn!(
            target: "ah_audit",
            event = "session_handoff_refused",
            notification_id = %notification.id,
            reason = "wrong remote-view press proof",
            "refused a remote-view answer to a browser handoff"
        );
        return Err(SessionHandoffError::PressProof);
    }
    let choice = match answer.choice {
        RemoteViewChoice::Done => "done",
        RemoteViewChoice::Decline => "decline",
    };
    let recorded = record_person_answer(
        store,
        registry,
        org_id,
        notification.id,
        ResponsePayload::Selection {
            choice_id: choice.to_string(),
        },
        PersonAnswerVia::RemoteView,
        "remote_view",
    )
    .await?;
    match recorded {
        Some(_) => Ok(()),
        None => Err(SessionHandoffError::Ended),
    }
}

/// Replace handoff `id`'s measurements (`payload.extras.handoff`) with
/// `measurements`. No other key of the request can be written this way.
pub async fn set_session_handoff_measurements(
    store: &NotificationStore,
    org_id: &str,
    id: uuid::Uuid,
    measurements: Value,
) -> Result<(), SessionHandoffError> {
    check_measurements(&measurements)?;
    store.set_payload_extra(org_id, id, HANDOFF_EXTRAS_KEY, measurements).await?;
    Ok(())
}

/// End handoff `id` for its broker: withdraw it if it is still open and
/// `withdraw` is set, then remove its view URL from the store.
pub async fn end_session_handoff(
    store: &NotificationStore,
    registry: &SinkRegistry,
    org_id: &str,
    id: uuid::Uuid,
    withdraw: bool,
) -> Result<EndedSessionHandoff, SessionHandoffError> {
    let withdrawn = if withdraw {
        retract_open_notification(store, registry, org_id, id).await?
    } else {
        false
    };
    scrub_person_answer_secret(store, org_id, id).await?;
    Ok(EndedSessionHandoff { withdrawn })
}

/// How many of the `operator` role's newest notifications a listing of one
/// session's handoffs reads at most. The store applies its row limit before
/// the kind filter, and the raising session is a `payload.extras` key it
/// cannot filter on, so the listing reads this many rows and filters them
/// here; a session's own handoffs are found as long as fewer than this many
/// newer notifications of the role precede them.
pub const MAX_LIST_SCAN_ROWS: u32 = 2_000;

/// The measurements of the handoffs `session_id` raised through the daemon,
/// newest first, at most `limit` of them: what `ah browser handoffs list`
/// prints inside a session. Other sessions' handoffs (and the role's other
/// notifications) never use up the `limit`.
pub async fn list_session_handoffs(
    store: &NotificationStore,
    org_id: &str,
    session_id: &str,
    since: Option<DateTime<Utc>>,
    limit: u32,
) -> Result<Vec<Value>, SessionHandoffError> {
    let filters = ListNotificationsFilters {
        since,
        until: None,
        state: None,
        kind: Some(NotificationKindMatcher::AnyOf(HANDOFF_KINDS.to_vec())),
        limit: Some(MAX_LIST_SCAN_ROWS.max(limit)),
    };
    let rows = store.list_notifications(org_id, &handoff_recipient(org_id), &filters).await?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            row.payload.extras.get(RAISED_BY_SESSION_EXTRAS_KEY).and_then(Value::as_str)
                == Some(session_id)
        })
        .filter_map(|row| row.payload.extras.get(HANDOFF_EXTRAS_KEY).cloned())
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: &str = "http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";

    #[test]
    fn only_a_remote_views_url_is_accepted() {
        assert!(is_remote_view_url(VIEW));
        assert!(is_remote_view_url(&format!("{VIEW}/")));
        for refused in [
            "https://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://localhost:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://127.0.0.1/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://127.0.0.1:45678/handoff/short",
            "http://127.0.0.1:45678/other/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://u:p@127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "http://127.0.0.1:45678/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899?x=1",
            "http://evil.example/handoff/aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899",
            "not a url",
        ] {
            assert!(!is_remote_view_url(refused), "{refused}");
        }
    }

    #[test]
    fn the_press_proof_is_bound_to_the_id_and_the_url_and_differs_from_the_answer_proof() {
        let id = uuid::Uuid::new_v4();
        let proof = remote_view_press_proof(id, VIEW);
        assert_eq!(proof.len(), 64);
        assert_eq!(proof, remote_view_press_proof(id, VIEW));
        assert_ne!(proof, remote_view_press_proof(uuid::Uuid::new_v4(), VIEW));
        assert_ne!(proof, remote_view_press_proof(id, &format!("{VIEW}0")));
        assert_ne!(proof, crate::person_answer_proof(id, VIEW));
    }
}
