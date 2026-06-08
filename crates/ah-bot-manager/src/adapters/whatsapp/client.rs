// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp Cloud API client (`WhatsAppApiClient` trait + Real + Mock).
//!
//! Hand-rolled over `reqwest`.  Meta's API is HTTPS REST, with bearer
//! authentication via the App's "permanent access token".  The base
//! URL `https://graph.facebook.com/v18.0/` is configurable via
//! [`RealWhatsAppApiClient::with_base_url`] so integration tests can
//! point at a wiremock instance.
//!
//! ## OrgInstall conventions (M1)
//!
//! Each call takes an `&OrgInstall`.  This adapter reads (all under
//! `install.extra` for M1; M2 promotes them to typed columns):
//!
//! - `access_token` — Meta-issued long-lived bearer token
//! - `phone_number_id` — the install's WhatsApp business phone-number id
//! - `app_secret` — the App Secret used for `X-Hub-Signature-256`
//!   verification (carried alongside the access token because the
//!   webhook handler needs both; the signature path lives in
//!   [`super::signature`])
//!
//! Tests inject the token + phone-number-id under `install.extra`
//! directly; production envelope-encrypts the token columns (M2).
//!
//! ## Endpoints covered
//!
//! | Method                       | WhatsApp API URL                              |
//! |------------------------------|-----------------------------------------------|
//! | `send_text_message`          | `POST /<phone_number_id>/messages`            |
//! | `send_template_message`      | `POST /<phone_number_id>/messages`            |
//! | `send_interactive_message`   | `POST /<phone_number_id>/messages`            |
//! | `mark_as_read`               | `POST /<message_id>/read`                     |
//! | `upload_media`               | `POST /<phone_number_id>/media`               |
//! | `download_media`             | `GET  /<media_id>`                            |
//! | `get_business_profile`       | `GET  /<phone_number_id>`                     |

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use super::templates::WhatsAppTemplate;
use crate::conversational_channel::{
    AttentionCapability, BodyFormat, ConversationUnit, ConversationalChannel, HeaderMap,
    InboundMessage, InboundTransport, InstallationAuthModel, MentionResolution, OnboardingStrategy,
    OrgInstall, SecretSource, WebhookSignatureScheme,
};

/// Channel-type identifier for this adapter.
pub const WHATSAPP_CHANNEL_TYPE: &str = "whatsapp";

/// Default Cloud API base URL.  Tests override via
/// [`RealWhatsAppApiClient::with_base_url`].
pub const DEFAULT_WHATSAPP_BASE_URL: &str = "https://graph.facebook.com/v18.0";

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

/// Errors returned by [`WhatsAppApiClient`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum WhatsAppError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// Cloud API returned a non-2xx response.
    #[error("WhatsApp API error: {status}: {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// `error.message` from the Cloud API response (or "(no body)").
        message: String,
    },
    /// Local protocol violation (missing token, malformed install,
    /// missing `phone_number_id`, etc.).
    #[error("invalid request: {0}")]
    Invalid(String),
    /// M2: attempted to send a free-form text outside the 24-hour
    /// session window.  Caller must supply a template name instead.
    /// M1 exposes the variant; the dispatcher gating lands in M2.
    #[error("outside 24-hour session window; template message required")]
    OutsideSessionWindow,
    /// M3: Cloud API returned a `429 Too Many Requests`.  Caller must
    /// pause outbound for the install until `resume_at` (Unix-seconds)
    /// has passed.  Parsed from the `Retry-After` header on the
    /// response (seconds OR HTTP-date form).
    #[error("WhatsApp Cloud API rate-limited; resume at {resume_at}")]
    RateLimited {
        /// Unix-seconds wall-clock at which the caller may retry.
        resume_at: i64,
    },
}

impl From<reqwest::Error> for WhatsAppError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// Business-profile snapshot returned by `GET /<phone_number_id>`.
/// M1 carries only the fields the M2 install-validate path needs;
/// M3 adds the verification status + display name + categories.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BusinessProfile {
    /// Phone number id (`id` in Meta's response).
    pub phone_number_id: String,
    /// Display phone number in E.164 form
    /// (`display_phone_number`).
    pub display_phone_number: String,
    /// Verified business name (`verified_name` when present).
    pub verified_name: Option<String>,
}

/// Interactive-message payload — either a button-set or a list.  M1
/// ships the API surface; M2 wires the click events into the
/// dispatcher for `/connect`-style flows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum InteractivePayload {
    /// `interactive.type = "button"` — up to 3 buttons under one body
    /// section.
    Buttons {
        /// Body text shown above the buttons.
        body: String,
        /// Each button gets an `id` (for the webhook callback) and a
        /// `title` (shown to the user).  Meta caps at 3 buttons.
        buttons: Vec<InteractiveButton>,
    },
    /// `interactive.type = "list"` — a header + body + a single
    /// section of rows.
    List {
        /// Body text shown above the list trigger.
        body: String,
        /// Label of the button that opens the list popover
        /// (Meta requires a non-empty value).
        button_label: String,
        /// Section rows; each row is `(id, title)`.  M1 supports a
        /// single section; M2 extends.
        rows: Vec<InteractiveListRow>,
    },
}

/// One interactive button.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InteractiveButton {
    /// Click-callback id (returned by Meta under
    /// `interactive.button_reply.id` on the webhook).
    pub id: String,
    /// User-visible button title.
    pub title: String,
}

/// One interactive list row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InteractiveListRow {
    /// Click-callback id (returned by Meta under
    /// `interactive.list_reply.id` on the webhook).
    pub id: String,
    /// User-visible row title.
    pub title: String,
    /// Optional row description.
    pub description: Option<String>,
}

/// Recorded `send_text_message` call (used by the mock outbox).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendTextMessageCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Recipient phone (E.164, no leading `+`).
    pub to: String,
    /// Message body.
    pub body: String,
}

/// Recorded `send_template_message` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendTemplateMessageCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Recipient phone (E.164, no leading `+`).
    pub to: String,
    /// Template payload.
    pub template: WhatsAppTemplate,
}

/// Recorded `send_interactive_message` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendInteractiveMessageCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Recipient phone (E.164, no leading `+`).
    pub to: String,
    /// Interactive payload.
    pub payload: InteractivePayload,
}

/// Recorded `mark_as_read` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkAsReadCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Message id Meta returned for the original message
    /// (the `wamid`).
    pub message_id: String,
}

/// Recorded `upload_media` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadMediaCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Bytes uploaded.
    pub bytes: Vec<u8>,
    /// MIME type.
    pub mime: String,
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// The 7-endpoint WhatsApp Cloud API surface needed by AH's dispatcher
/// + onboarding flow.  All methods take `&OrgInstall` so the
/// per-install access token + `phone_number_id` travel together.
#[async_trait]
pub trait WhatsAppApiClient: Send + Sync {
    /// `POST /<phone_number_id>/messages` with `type = "text"`.
    /// Returns the Cloud API's `messages[0].id` (the outbound wamid).
    async fn send_text_message(
        &self,
        install: &OrgInstall,
        to: &str,
        body: &str,
    ) -> Result<String, WhatsAppError>;

    /// `POST /<phone_number_id>/messages` with `type = "template"`.
    /// Returns the outbound wamid.
    async fn send_template_message(
        &self,
        install: &OrgInstall,
        to: &str,
        template: &WhatsAppTemplate,
    ) -> Result<String, WhatsAppError>;

    /// `POST /<phone_number_id>/messages` with `type = "interactive"`.
    /// Returns the outbound wamid.
    async fn send_interactive_message(
        &self,
        install: &OrgInstall,
        to: &str,
        interactive: &InteractivePayload,
    ) -> Result<String, WhatsAppError>;

    /// `POST /<message_id>/read` with `messaging_product = whatsapp`,
    /// `status = read`.
    async fn mark_as_read(
        &self,
        install: &OrgInstall,
        message_id: &str,
    ) -> Result<(), WhatsAppError>;

    /// `POST /<phone_number_id>/media` — multipart upload.  Returns
    /// the media id Meta assigned.
    async fn upload_media(
        &self,
        install: &OrgInstall,
        file_bytes: &[u8],
        mime: &str,
    ) -> Result<String, WhatsAppError>;

    /// `GET /<media_id>` — fetch a media object's bytes.
    async fn download_media(
        &self,
        install: &OrgInstall,
        media_id: &str,
    ) -> Result<Vec<u8>, WhatsAppError>;

    /// `GET /<phone_number_id>` — business-profile snapshot used by
    /// the M2 install-validate path.
    async fn get_business_profile(
        &self,
        install: &OrgInstall,
    ) -> Result<BusinessProfile, WhatsAppError>;
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`WhatsAppApiClient`] backed by `reqwest`.
#[derive(Debug, Clone)]
pub struct RealWhatsAppApiClient {
    http: reqwest::Client,
    base_url: String,
}

impl Default for RealWhatsAppApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RealWhatsAppApiClient {
    /// Construct a real client targeting the canonical Meta Graph API
    /// base URL.
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: DEFAULT_WHATSAPP_BASE_URL.to_string(),
        }
    }

    /// Override the base URL.  Used by integration tests to redirect
    /// to a wiremock instance.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Lookup an install's bearer access token from
    /// `install.extra.access_token`.
    fn access_token(install: &OrgInstall) -> Result<&str, WhatsAppError> {
        install
            .extra
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WhatsAppError::Invalid("install missing access_token".into()))
    }

    /// Lookup an install's `phone_number_id`.
    fn phone_number_id(install: &OrgInstall) -> Result<&str, WhatsAppError> {
        install
            .extra
            .get("phone_number_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| WhatsAppError::Invalid("install missing phone_number_id".into()))
    }

    fn endpoint(&self, segment: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        let seg = segment.trim_start_matches('/');
        format!("{base}/{seg}")
    }

    async fn post_json(
        &self,
        url: &str,
        token: &str,
        body: &Value,
    ) -> Result<Value, WhatsAppError> {
        let resp = self
            .http
            .post(url)
            .bearer_auth(token)
            .json(body)
            .send()
            .await
            .map_err(WhatsAppError::from)?;
        Self::decode_response(resp).await
    }

    async fn get_json(&self, url: &str, token: &str) -> Result<Value, WhatsAppError> {
        let resp = self
            .http
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(WhatsAppError::from)?;
        Self::decode_response(resp).await
    }

    async fn decode_response(resp: reqwest::Response) -> Result<Value, WhatsAppError> {
        let status = resp.status();
        // M3: extract the `Retry-After` header BEFORE consuming the
        // response body so a 429 can surface a typed
        // `WhatsAppError::RateLimited { resume_at }`.
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = resp.text().await.map_err(WhatsAppError::from)?;
        if status.as_u16() == 429 {
            let now = chrono::Utc::now().timestamp();
            let resume_at = super::rate_limit::parse_retry_after(retry_after.as_deref(), now)
                // Default fallback when Meta omits Retry-After: 60s
                // pause (a conservative back-off — Meta's docs say
                // a per-app bucket recovers within "a few seconds to a
                // minute" depending on the breach).
                .unwrap_or(now + 60);
            return Err(WhatsAppError::RateLimited { resume_at });
        }
        if !status.is_success() {
            let message = if text.is_empty() {
                "(no body)".to_string()
            } else {
                text.clone()
            };
            return Err(WhatsAppError::Api {
                status: status.as_u16(),
                message,
            });
        }
        if text.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| WhatsAppError::Invalid(e.to_string()))
    }

    /// Helper for the three `messages` endpoints: extract the
    /// outbound wamid Meta returns in `messages[0].id`.
    fn extract_wamid(resp: &Value) -> Result<String, WhatsAppError> {
        resp.pointer("/messages/0/id")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| WhatsAppError::Invalid("response missing messages[0].id".into()))
    }
}

#[async_trait]
impl WhatsAppApiClient for RealWhatsAppApiClient {
    async fn send_text_message(
        &self,
        install: &OrgInstall,
        to: &str,
        body: &str,
    ) -> Result<String, WhatsAppError> {
        let token = Self::access_token(install)?;
        let phone_number_id = Self::phone_number_id(install)?;
        let url = self.endpoint(&format!("{phone_number_id}/messages"));
        let payload = json!({
            "messaging_product": "whatsapp",
            "to": to,
            "type": "text",
            "text": {"body": body},
        });
        let resp = self.post_json(&url, token, &payload).await?;
        Self::extract_wamid(&resp)
    }

    async fn send_template_message(
        &self,
        install: &OrgInstall,
        to: &str,
        template: &WhatsAppTemplate,
    ) -> Result<String, WhatsAppError> {
        let token = Self::access_token(install)?;
        let phone_number_id = Self::phone_number_id(install)?;
        let url = self.endpoint(&format!("{phone_number_id}/messages"));
        let payload = template.render(to);
        let resp = self.post_json(&url, token, &payload).await?;
        Self::extract_wamid(&resp)
    }

    async fn send_interactive_message(
        &self,
        install: &OrgInstall,
        to: &str,
        interactive: &InteractivePayload,
    ) -> Result<String, WhatsAppError> {
        let token = Self::access_token(install)?;
        let phone_number_id = Self::phone_number_id(install)?;
        let url = self.endpoint(&format!("{phone_number_id}/messages"));
        let payload = interactive_payload_to_json(to, interactive);
        let resp = self.post_json(&url, token, &payload).await?;
        Self::extract_wamid(&resp)
    }

    async fn mark_as_read(
        &self,
        install: &OrgInstall,
        message_id: &str,
    ) -> Result<(), WhatsAppError> {
        let token = Self::access_token(install)?;
        let phone_number_id = Self::phone_number_id(install)?;
        let url = self.endpoint(&format!("{phone_number_id}/messages"));
        let payload = json!({
            "messaging_product": "whatsapp",
            "status": "read",
            "message_id": message_id,
        });
        self.post_json(&url, token, &payload).await?;
        Ok(())
    }

    async fn upload_media(
        &self,
        install: &OrgInstall,
        file_bytes: &[u8],
        mime: &str,
    ) -> Result<String, WhatsAppError> {
        // M1 ships a minimal hand-built `multipart/form-data` body so
        // we don't have to opt the workspace into reqwest's
        // `multipart` feature (the dispatcher's M1 round-trip doesn't
        // exercise media; uploads land in M2 when interactive replies
        // need them).  The boundary is fixed for determinism — Meta
        // accepts any RFC-2046 boundary string.
        let token = Self::access_token(install)?;
        let phone_number_id = Self::phone_number_id(install)?;
        let url = self.endpoint(&format!("{phone_number_id}/media"));
        let boundary = "----ah-whatsapp-m1-boundary";
        let mut body: Vec<u8> = Vec::with_capacity(file_bytes.len() + 512);
        write_field(&mut body, boundary, "messaging_product", "whatsapp");
        write_field(&mut body, boundary, "type", mime);
        write_file_field(&mut body, boundary, "file", "media", mime, file_bytes);
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

        let content_type = format!("multipart/form-data; boundary={boundary}");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .map_err(WhatsAppError::from)?;
        let value = Self::decode_response(resp).await?;
        value
            .get("id")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| WhatsAppError::Invalid("upload_media response missing id".into()))
    }

    async fn download_media(
        &self,
        install: &OrgInstall,
        media_id: &str,
    ) -> Result<Vec<u8>, WhatsAppError> {
        let token = Self::access_token(install)?;
        // Step 1: GET /<media_id> → media URL.
        let url = self.endpoint(media_id);
        let meta = self.get_json(&url, token).await?;
        let media_url = meta
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| WhatsAppError::Invalid("download_media response missing url".into()))?;
        // Step 2: GET the media URL itself (bearer-auth too).
        let resp = self
            .http
            .get(media_url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(WhatsAppError::from)?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(WhatsAppError::from)?;
        if !status.is_success() {
            return Err(WhatsAppError::Api {
                status: status.as_u16(),
                message: format!("media bytes fetch failed; {} bytes returned", bytes.len()),
            });
        }
        Ok(bytes.to_vec())
    }

    async fn get_business_profile(
        &self,
        install: &OrgInstall,
    ) -> Result<BusinessProfile, WhatsAppError> {
        let token = Self::access_token(install)?;
        let phone_number_id = Self::phone_number_id(install)?;
        let url = self.endpoint(phone_number_id);
        let value = self.get_json(&url, token).await?;
        Ok(BusinessProfile {
            phone_number_id: value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(phone_number_id)
                .to_string(),
            display_phone_number: value
                .get("display_phone_number")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            verified_name: value.get("verified_name").and_then(Value::as_str).map(String::from),
        })
    }
}

/// Append one `--boundary` text field to a multipart body.
fn write_field(body: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(value.as_bytes());
    body.extend_from_slice(b"\r\n");
}

/// Append a `--boundary` file field to a multipart body.
fn write_file_field(
    body: &mut Vec<u8>,
    boundary: &str,
    name: &str,
    filename: &str,
    content_type: &str,
    bytes: &[u8],
) {
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n",)
            .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n");
}

/// Render an [`InteractivePayload`] into the JSON body Meta's
/// `POST /<phone_number_id>/messages` endpoint expects for the
/// `interactive` message type.
pub fn interactive_payload_to_json(to: &str, payload: &InteractivePayload) -> Value {
    match payload {
        InteractivePayload::Buttons { body, buttons } => {
            let action_buttons: Vec<Value> = buttons
                .iter()
                .map(|b| {
                    json!({
                        "type": "reply",
                        "reply": {"id": b.id, "title": b.title},
                    })
                })
                .collect();
            json!({
                "messaging_product": "whatsapp",
                "to": to,
                "type": "interactive",
                "interactive": {
                    "type": "button",
                    "body": {"text": body},
                    "action": {"buttons": action_buttons},
                }
            })
        }
        InteractivePayload::List {
            body,
            button_label,
            rows,
        } => {
            let json_rows: Vec<Value> = rows
                .iter()
                .map(|r| {
                    let mut v = json!({"id": r.id, "title": r.title});
                    if let Some(desc) = &r.description {
                        v["description"] = Value::String(desc.clone());
                    }
                    v
                })
                .collect();
            json!({
                "messaging_product": "whatsapp",
                "to": to,
                "type": "interactive",
                "interactive": {
                    "type": "list",
                    "body": {"text": body},
                    "action": {
                        "button": button_label,
                        "sections": [{"rows": json_rows}],
                    }
                }
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// In-process [`WhatsAppApiClient`] for tests that do not want to spin
/// up a wiremock instance — used by the cross-network matrix harness
/// plus by the adapter unit tests.  Records every outbound call into
/// an in-memory outbox and emits synthetic wamids of the form
/// `wamid.mock-<n>`.
///
/// State is `Arc<Mutex<…>>` and the wrapper is cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct MockWhatsAppApiClient {
    inner: Arc<MockState>,
}

#[derive(Debug, Default)]
struct MockState {
    text_outbox: Mutex<Vec<SendTextMessageCall>>,
    template_outbox: Mutex<Vec<SendTemplateMessageCall>>,
    interactive_outbox: Mutex<Vec<SendInteractiveMessageCall>>,
    mark_as_read_outbox: Mutex<Vec<MarkAsReadCall>>,
    upload_outbox: Mutex<Vec<UploadMediaCall>>,
    media_store: Mutex<std::collections::HashMap<String, Vec<u8>>>,
    business_profiles: Mutex<std::collections::HashMap<String, BusinessProfile>>,
    next_wamid: Mutex<u64>,
}

impl MockWhatsAppApiClient {
    /// Build a fresh, empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every `send_text_message` call.
    pub fn text_outbox(&self) -> Vec<SendTextMessageCall> {
        self.inner.text_outbox.lock().expect("mock text outbox lock").clone()
    }

    /// Snapshot of every `send_template_message` call.
    pub fn template_outbox(&self) -> Vec<SendTemplateMessageCall> {
        self.inner.template_outbox.lock().expect("mock template outbox lock").clone()
    }

    /// Snapshot of every `send_interactive_message` call.
    pub fn interactive_outbox(&self) -> Vec<SendInteractiveMessageCall> {
        self.inner
            .interactive_outbox
            .lock()
            .expect("mock interactive outbox lock")
            .clone()
    }

    /// Snapshot of every `mark_as_read` call.
    pub fn mark_as_read_outbox(&self) -> Vec<MarkAsReadCall> {
        self.inner
            .mark_as_read_outbox
            .lock()
            .expect("mock mark-as-read outbox lock")
            .clone()
    }

    /// Snapshot of every `upload_media` call.
    pub fn upload_outbox(&self) -> Vec<UploadMediaCall> {
        self.inner.upload_outbox.lock().expect("mock upload outbox lock").clone()
    }

    /// Seed a media id → bytes mapping the mock returns from
    /// `download_media`.
    pub fn set_media(&self, media_id: &str, bytes: Vec<u8>) {
        self.inner
            .media_store
            .lock()
            .expect("mock media store lock")
            .insert(media_id.to_string(), bytes);
    }

    /// Seed a business-profile response keyed by `phone_number_id`.
    pub fn set_business_profile(&self, phone_number_id: &str, profile: BusinessProfile) {
        self.inner
            .business_profiles
            .lock()
            .expect("mock business profile lock")
            .insert(phone_number_id.to_string(), profile);
    }

    fn allocate_wamid(&self) -> String {
        let mut guard = self.inner.next_wamid.lock().expect("mock wamid lock");
        let n = *guard;
        *guard = n + 1;
        format!("wamid.mock-{n}")
    }
}

#[async_trait]
impl WhatsAppApiClient for MockWhatsAppApiClient {
    async fn send_text_message(
        &self,
        install: &OrgInstall,
        to: &str,
        body: &str,
    ) -> Result<String, WhatsAppError> {
        let call = SendTextMessageCall {
            install_id: install.id.clone(),
            to: to.to_string(),
            body: body.to_string(),
        };
        self.inner.text_outbox.lock().expect("mock text outbox lock").push(call);
        Ok(self.allocate_wamid())
    }

    async fn send_template_message(
        &self,
        install: &OrgInstall,
        to: &str,
        template: &WhatsAppTemplate,
    ) -> Result<String, WhatsAppError> {
        let call = SendTemplateMessageCall {
            install_id: install.id.clone(),
            to: to.to_string(),
            template: template.clone(),
        };
        self.inner.template_outbox.lock().expect("mock template outbox lock").push(call);
        Ok(self.allocate_wamid())
    }

    async fn send_interactive_message(
        &self,
        install: &OrgInstall,
        to: &str,
        interactive: &InteractivePayload,
    ) -> Result<String, WhatsAppError> {
        let call = SendInteractiveMessageCall {
            install_id: install.id.clone(),
            to: to.to_string(),
            payload: interactive.clone(),
        };
        self.inner
            .interactive_outbox
            .lock()
            .expect("mock interactive outbox lock")
            .push(call);
        Ok(self.allocate_wamid())
    }

    async fn mark_as_read(
        &self,
        install: &OrgInstall,
        message_id: &str,
    ) -> Result<(), WhatsAppError> {
        let call = MarkAsReadCall {
            install_id: install.id.clone(),
            message_id: message_id.to_string(),
        };
        self.inner
            .mark_as_read_outbox
            .lock()
            .expect("mock mark-as-read outbox lock")
            .push(call);
        Ok(())
    }

    async fn upload_media(
        &self,
        install: &OrgInstall,
        file_bytes: &[u8],
        mime: &str,
    ) -> Result<String, WhatsAppError> {
        let media_id = self.allocate_wamid();
        let call = UploadMediaCall {
            install_id: install.id.clone(),
            bytes: file_bytes.to_vec(),
            mime: mime.to_string(),
        };
        self.inner.upload_outbox.lock().expect("mock upload outbox lock").push(call);
        self.inner
            .media_store
            .lock()
            .expect("mock media store lock")
            .insert(media_id.clone(), file_bytes.to_vec());
        Ok(media_id)
    }

    async fn download_media(
        &self,
        _install: &OrgInstall,
        media_id: &str,
    ) -> Result<Vec<u8>, WhatsAppError> {
        let store = self.inner.media_store.lock().expect("mock media store lock");
        store
            .get(media_id)
            .cloned()
            .ok_or_else(|| WhatsAppError::Invalid(format!("no seeded media for {media_id}")))
    }

    async fn get_business_profile(
        &self,
        install: &OrgInstall,
    ) -> Result<BusinessProfile, WhatsAppError> {
        let phone_number_id =
            install.extra.get("phone_number_id").and_then(Value::as_str).unwrap_or("");
        let store = self.inner.business_profiles.lock().expect("mock business profile lock");
        if let Some(p) = store.get(phone_number_id) {
            return Ok(p.clone());
        }
        Ok(BusinessProfile {
            phone_number_id: phone_number_id.to_string(),
            display_phone_number: format!("+{phone_number_id}"),
            verified_name: None,
        })
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

fn whatsapp_webhook_scheme() -> WebhookSignatureScheme {
    WebhookSignatureScheme::HmacSha256 {
        header: super::signature::WHATSAPP_SIGNATURE_HEADER.to_string(),
        secret_source: SecretSource::OrgInstall,
    }
}

impl ConversationalChannel for RealWhatsAppApiClient {
    fn channel_type(&self) -> &str {
        WHATSAPP_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::Markdown
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::Addressed
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::BotToken
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        whatsapp_webhook_scheme()
    }
    fn bot_handle(&self) -> &str {
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::Webhook
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, _install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        // M2 replaces this with the real wa.me deep-link
        // (`https://wa.me/<bot_phone>?text=/bind%20<token>`) flow; the
        // M1 stub renders a deterministic placeholder so the trait
        // type-checks and so onboarding-driven tests can round-trip.
        OnboardingStrategy::DeepLink {
            url: format!("https://wa.me/?text=/bind%20{jwt}"),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        // `wa.me/<bot_phone>` opens a chat with the install's
        // business number, when known.
        install
            .extra
            .get("display_phone_number")
            .and_then(Value::as_str)
            .map(|s| s.trim_start_matches('+').to_string())
            .map(|num| format!("https://wa.me/{num}"))
            .unwrap_or_else(|| "https://wa.me/".to_string())
    }
    fn parse_inbound(&self, _raw: &Value) -> Option<InboundMessage> {
        // WhatsApp inbound flows through the dispatcher's
        // [`super::events::parse_inbound`] path which returns
        // `Vec<ParsedWhatsAppEvent>` (one envelope may carry many
        // messages); the generic `parse_inbound` JSON surface isn't
        // used.
        None
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        // The wamid lives inside the body
        // (`entry[].changes[].value.messages[].id`); the webhook
        // handler walks the JSON itself.  There is no
        // header-level idempotency key.
        None
    }
}

impl ConversationalChannel for MockWhatsAppApiClient {
    fn channel_type(&self) -> &str {
        WHATSAPP_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::Markdown
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::Addressed
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::BotToken
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        whatsapp_webhook_scheme()
    }
    fn bot_handle(&self) -> &str {
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::Webhook
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, _install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        OnboardingStrategy::DeepLink {
            url: format!("https://wa.me/?text=/bind%20{jwt}"),
        }
    }
    fn open_user_chat_url(&self, _install: &OrgInstall) -> String {
        "https://wa.me/".to_string()
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        None
    }
}
