// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip REST API client (`ZulipApiClient` trait + Real + Mock).
//!
//! Hand-rolled over `reqwest`.  Zulip's REST surface is HTTPS JSON with
//! HTTP Basic authentication (`<bot_email>:<bot_api_key>`).  The base
//! URL is per-install (`https://<org>.zulipchat.com` for Cloud,
//! `https://chat.example.com` for self-hosted) and resolved at call
//! time from [`OrgInstall::extra`]`["platform_base_url"]`.
//!
//! ## OrgInstall conventions (M1)
//!
//! Each call takes an `&OrgInstall`.  This adapter reads (all under
//! `install.extra` for M1; M2 promotes them to typed columns):
//!
//! - `platform_base_url` — `https://<realm>.zulipchat.com` or
//!   `https://chat.example.com` (REQUIRED, falls back to
//!   [`DEFAULT_ZULIP_BASE_URL`] only if absent).
//! - `bot_email` — the bot account's email (e.g.
//!   `agent-harbor-bot@acme.zulipchat.com`).
//! - `bot_api_key` — the bot's long-lived API key (40 chars).
//! - `bot_full_name` — the bot's display name; populates the rendered
//!   `@**<bot>**` mention.  Optional.
//!
//! ## Endpoints covered
//!
//! | Method                       | Zulip API URL                                   |
//! |------------------------------|-------------------------------------------------|
//! | `send_message_stream`        | `POST /api/v1/messages` (type=stream)           |
//! | `send_message_dm`            | `POST /api/v1/messages` (type=private)          |
//! | `get_messages`               | `GET  /api/v1/messages`                         |
//! | `get_streams`                | `GET  /api/v1/streams`                          |
//! | `get_topics`                 | `GET  /api/v1/users/me/<stream_id>/topics`      |
//! | `get_user`                   | `GET  /api/v1/users/<user_id>`                  |
//! | `get_user_by_email`          | `GET  /api/v1/users/<email>`                    |
//! | `get_subscribed_streams`     | `GET  /api/v1/users/me/subscriptions`           |
//! | `register_event_queue` (M3)  | `POST /api/v1/register`                         |
//! | `get_events`         (M3)    | `GET  /api/v1/events`                           |

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use crate::conversational_channel::{
    AttentionCapability, BodyFormat, ContextRef, ConversationUnit, ConversationalChannel, HeaderMap,
    InboundMessage, InboundTransport, InstallationAuthModel, MentionResolution, OnboardingStrategy,
    OrgInstall, WebhookSignatureScheme,
};

/// Channel-type identifier for this adapter.
pub const ZULIP_CHANNEL_TYPE: &str = "zulip";

/// Default Zulip Cloud base URL.  Tests override via
/// [`RealZulipApiClient::with_base_url`].  Production installs must
/// always carry a per-install `platform_base_url` (Cloud installs use
/// their realm subdomain; self-hosted installs use their own URL) —
/// this constant is the "no install info" fallback only.
pub const DEFAULT_ZULIP_BASE_URL: &str = "https://zulip.com";

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

/// Errors returned by [`ZulipApiClient`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum ZulipError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// Zulip API returned `result: "error"` or a non-2xx response.
    #[error("Zulip API error: {code:?}: {message}")]
    Api {
        /// Zulip's `code` field (e.g. `"BAD_EVENT_QUEUE_ID"`,
        /// `"INVALID_API_KEY"`), when present.
        code: Option<String>,
        /// Zulip's `msg` field.
        message: String,
    },
    /// Local protocol violation (missing api key, missing base URL,
    /// missing bot email, etc.).
    #[error("invalid request: {0}")]
    Invalid(String),
}

impl From<reqwest::Error> for ZulipError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// Minimal Zulip `User` shape used by the dispatcher.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZulipUser {
    /// Numeric user id.
    pub user_id: u64,
    /// Display name (Zulip `full_name`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub full_name: String,
    /// Email (when scope permits).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub email: String,
    /// True when the account is a bot.
    #[serde(default)]
    pub is_bot: bool,
}

/// Minimal Zulip `Stream` shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZulipStream {
    /// Numeric stream id.
    pub stream_id: u64,
    /// Stream name (e.g. `"general"`, `"backend"`).
    pub name: String,
    /// Optional description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// Minimal Zulip `Topic` shape (one per stream:topic pair).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZulipTopic {
    /// Topic subject (the per-stream conversation container name).
    pub name: String,
    /// `max_id`: the id of the most recent message in the topic.
    /// Used by the supervisor for cursor-resumption.
    #[serde(default)]
    pub max_id: u64,
}

/// Minimal Zulip `Message` shape (subset of fields the dispatcher
/// + history fetch need).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZulipMessage {
    /// Numeric message id (unique per realm).
    pub id: u64,
    /// Sender's user id.
    pub sender_id: u64,
    /// Stream id (when `type == "stream"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<u64>,
    /// Topic subject (Zulip's `subject` field, when `type == "stream"`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subject: String,
    /// Message kind: `"stream"` or `"private"`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub r#type: String,
    /// Raw Markdown content.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    /// Server-side timestamp (Unix seconds).
    #[serde(default)]
    pub timestamp: i64,
}

/// Result of `POST /api/v1/register` (M3's EventQueue long-poll setup).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventQueueRegistration {
    /// Server-assigned queue id (carried on every subsequent
    /// `get_events` call).
    pub queue_id: String,
    /// Most-recent event id at registration time; the supervisor uses
    /// this as the cursor for the first `get_events` poll.
    pub last_event_id: i64,
}

/// One event delivered via M3's EventQueue long-poll.  M1 stubs the
/// surface so tests can construct events; M3 wires the supervisor.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZulipEvent {
    /// Monotonic per-queue event id.
    pub id: i64,
    /// Event kind (`"message"`, `"heartbeat"`, ...).
    pub r#type: String,
    /// When `type == "message"`, the message payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<ZulipMessage>,
}

/// Recorded `send_message_stream` call (used by the mock outbox).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendStreamMessageCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Stream name (Zulip's `to` field uses the stream NAME, not id,
    /// for outbound).
    pub stream: String,
    /// Topic subject — the conversation container; preserved on reply
    /// so the bot's response threads correctly.
    pub topic: String,
    /// Markdown body.
    pub content: String,
}

/// Recorded `send_message_dm` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendDmMessageCall {
    /// Install id the call targeted.
    pub install_id: String,
    /// Recipient user ids.
    pub to_user_ids: Vec<u64>,
    /// Markdown body.
    pub content: String,
}

/// The 10-endpoint Zulip REST surface needed by AH's dispatcher and
/// onboarding flow.  All methods take `&OrgInstall` so the per-tenant
/// API key + base URL travel together.  Methods are async and
/// `Send + Sync`.
#[async_trait]
pub trait ZulipApiClient: Send + Sync {
    /// `POST /api/v1/messages` with `type=stream`.  Returns the new
    /// message's id.
    async fn send_message_stream(
        &self,
        install: &OrgInstall,
        stream: &str,
        topic: &str,
        content: &str,
    ) -> Result<u64, ZulipError>;

    /// `POST /api/v1/messages` with `type=private`.  Returns the new
    /// message's id.
    async fn send_message_dm(
        &self,
        install: &OrgInstall,
        to_user_ids: &[u64],
        content: &str,
    ) -> Result<u64, ZulipError>;

    /// `GET /api/v1/messages` — fetch messages matching a narrow.
    async fn get_messages(
        &self,
        install: &OrgInstall,
        narrow: &str,
        num_before: u32,
    ) -> Result<Vec<ZulipMessage>, ZulipError>;

    /// `GET /api/v1/streams`.
    async fn get_streams(&self, install: &OrgInstall) -> Result<Vec<ZulipStream>, ZulipError>;

    /// `GET /api/v1/users/me/<stream_id>/topics`.
    async fn get_topics(
        &self,
        install: &OrgInstall,
        stream_id: u64,
    ) -> Result<Vec<ZulipTopic>, ZulipError>;

    /// `GET /api/v1/users/<user_id>`.
    async fn get_user(&self, install: &OrgInstall, user_id: u64) -> Result<ZulipUser, ZulipError>;

    /// `GET /api/v1/users/me` — Zulip's "who am I?" endpoint.  Used by
    /// the install handler to validate the bot's API key + extract
    /// the bot's numeric `user_id` (which the dispatcher later compares
    /// against `sender_id` when filtering out self-echoes).
    async fn get_user_me(&self, install: &OrgInstall) -> Result<ZulipUser, ZulipError>;

    /// `GET /api/v1/users/<email>`.
    async fn get_user_by_email(
        &self,
        install: &OrgInstall,
        email: &str,
    ) -> Result<ZulipUser, ZulipError>;

    /// `GET /api/v1/users/me/subscriptions`.
    async fn get_subscribed_streams(
        &self,
        install: &OrgInstall,
    ) -> Result<Vec<ZulipStream>, ZulipError>;

    /// `POST /api/v1/register` — M3 wires the EventQueue long-poll;
    /// M1 stubs this so the trait is complete.
    async fn register_event_queue(
        &self,
        install: &OrgInstall,
        event_types: &[&str],
    ) -> Result<EventQueueRegistration, ZulipError>;

    /// `GET /api/v1/events` — M3 long-poll for new events.
    async fn get_events(
        &self,
        install: &OrgInstall,
        queue_id: &str,
        last_event_id: i64,
    ) -> Result<Vec<ZulipEvent>, ZulipError>;

    /// Downcast support, mirroring the Slack/GitHub adapter pattern.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`ZulipApiClient`] talking to Zulip Cloud or a
/// self-hosted realm.  Per-install `platform_base_url` resolves the
/// URL prefix at call time; the client-level [`Self::with_base_url`]
/// is only the fallback for installs without one (used by the M1
/// integration tests).
#[derive(Debug, Clone)]
pub struct RealZulipApiClient {
    base_url: String,
    client: reqwest::Client,
}

impl Default for RealZulipApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RealZulipApiClient {
    /// Construct a new client with the canonical default base URL.
    pub fn new() -> Self {
        Self {
            base_url: DEFAULT_ZULIP_BASE_URL.to_string(),
            client: reqwest::Client::new(),
        }
    }

    /// Override the base URL (used by integration tests pointing at a
    /// wiremock instance, and as the no-install-base-URL fallback).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Resolve the per-call base URL.  When the install carries a
    /// `platform_base_url` in `extra`, it wins over the client's
    /// default.  Returns the URL without a trailing slash.
    fn resolve_base_url(&self, install: &OrgInstall) -> String {
        if let Some(url) = install.extra.get("platform_base_url").and_then(|v| v.as_str()) {
            if !url.is_empty() {
                return url.trim_end_matches('/').to_string();
            }
        }
        self.base_url.trim_end_matches('/').to_string()
    }

    /// Compose a REST endpoint URL against the install's resolved
    /// base URL.
    fn endpoint(&self, install: &OrgInstall, path: &str) -> String {
        format!("{}/api/v1{}", self.resolve_base_url(install), path)
    }

    /// Extract the bot email used for HTTP Basic auth.
    fn bot_email<'a>(&self, install: &'a OrgInstall) -> Result<&'a str, ZulipError> {
        install
            .extra
            .get("bot_email")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ZulipError::Invalid("OrgInstall missing bot_email in extra".to_string())
            })
    }

    /// Extract the bot API key used for HTTP Basic auth.
    fn bot_api_key<'a>(&self, install: &'a OrgInstall) -> Result<&'a str, ZulipError> {
        install
            .extra
            .get("bot_api_key")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ZulipError::Invalid("OrgInstall missing bot_api_key in extra".to_string())
            })
    }

    /// Decode a Zulip JSON response envelope.  Zulip wraps every
    /// response in `{result: "success"|"error", msg: "...", code: "...", ...}`.
    /// Errors surface the `code` and `msg` fields.
    async fn decode<T: for<'de> Deserialize<'de>>(
        resp: reqwest::Response,
    ) -> Result<T, ZulipError> {
        let status = resp.status();
        let bytes = resp.bytes().await?;
        let raw: Value = serde_json::from_slice(&bytes).map_err(|e| {
            ZulipError::Http(format!(
                "non-JSON Zulip response (status {status}): {e}"
            ))
        })?;
        let result = raw.get("result").and_then(Value::as_str).unwrap_or("");
        if result != "success" {
            let code = raw.get("code").and_then(Value::as_str).map(String::from);
            let message = raw
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("(no msg)")
                .to_string();
            return Err(ZulipError::Api { code, message });
        }
        serde_json::from_value(raw).map_err(|e| {
            ZulipError::Http(format!("Zulip response deserialization failed: {e}"))
        })
    }
}

#[async_trait]
impl ZulipApiClient for RealZulipApiClient {
    async fn send_message_stream(
        &self,
        install: &OrgInstall,
        stream: &str,
        topic: &str,
        content: &str,
    ) -> Result<u64, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let form = [
            ("type", "stream"),
            ("to", stream),
            ("topic", topic),
            ("content", content),
        ];
        let resp = self
            .client
            .post(self.endpoint(install, "/messages"))
            .basic_auth(email, Some(api_key))
            .form(&form)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            id: Option<u64>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.id.unwrap_or_default())
    }

    async fn send_message_dm(
        &self,
        install: &OrgInstall,
        to_user_ids: &[u64],
        content: &str,
    ) -> Result<u64, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        // Zulip's `to` field for private messages is a JSON-encoded
        // array of user ids.
        let to_json = serde_json::to_string(to_user_ids)
            .map_err(|e| ZulipError::Invalid(format!("serialize to_user_ids: {e}")))?;
        let form = [
            ("type", "private"),
            ("to", to_json.as_str()),
            ("content", content),
        ];
        let resp = self
            .client
            .post(self.endpoint(install, "/messages"))
            .basic_auth(email, Some(api_key))
            .form(&form)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            id: Option<u64>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.id.unwrap_or_default())
    }

    async fn get_messages(
        &self,
        install: &OrgInstall,
        narrow: &str,
        num_before: u32,
    ) -> Result<Vec<ZulipMessage>, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let resp = self
            .client
            .get(self.endpoint(install, "/messages"))
            .basic_auth(email, Some(api_key))
            .query(&[
                ("anchor", "newest".to_string()),
                ("narrow", narrow.to_string()),
                ("num_before", num_before.to_string()),
                ("num_after", "0".to_string()),
            ])
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            messages: Vec<ZulipMessage>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.messages)
    }

    async fn get_streams(&self, install: &OrgInstall) -> Result<Vec<ZulipStream>, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let resp = self
            .client
            .get(self.endpoint(install, "/streams"))
            .basic_auth(email, Some(api_key))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            streams: Vec<ZulipStream>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.streams)
    }

    async fn get_topics(
        &self,
        install: &OrgInstall,
        stream_id: u64,
    ) -> Result<Vec<ZulipTopic>, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let path = format!("/users/me/{stream_id}/topics");
        let resp = self
            .client
            .get(self.endpoint(install, &path))
            .basic_auth(email, Some(api_key))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            topics: Vec<ZulipTopic>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.topics)
    }

    async fn get_user(&self, install: &OrgInstall, user_id: u64) -> Result<ZulipUser, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let path = format!("/users/{user_id}");
        let resp = self
            .client
            .get(self.endpoint(install, &path))
            .basic_auth(email, Some(api_key))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            user: ZulipUser,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.user)
    }

    async fn get_user_me(&self, install: &OrgInstall) -> Result<ZulipUser, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let resp = self
            .client
            .get(self.endpoint(install, "/users/me"))
            .basic_auth(email, Some(api_key))
            .send()
            .await?;
        // Zulip's `/users/me` response carries the user's fields at the
        // top level of the JSON object (not under a `user` key) — the
        // common envelope (`result`, `msg`) is on the side.
        let status = resp.status();
        let bytes = resp.bytes().await?;
        let raw: Value = serde_json::from_slice(&bytes).map_err(|e| {
            ZulipError::Http(format!(
                "non-JSON Zulip response (status {status}): {e}"
            ))
        })?;
        let result = raw.get("result").and_then(Value::as_str).unwrap_or("");
        if result != "success" {
            let code = raw.get("code").and_then(Value::as_str).map(String::from);
            let message = raw
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("(no msg)")
                .to_string();
            return Err(ZulipError::Api { code, message });
        }
        // Build a ZulipUser from top-level fields.  The realm fills in
        // `user_id`, `full_name`, `email`, `is_bot` directly on /users/me.
        Ok(ZulipUser {
            user_id: raw.get("user_id").and_then(Value::as_u64).unwrap_or(0),
            full_name: raw
                .get("full_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            email: raw
                .get("email")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            is_bot: raw.get("is_bot").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    async fn get_user_by_email(
        &self,
        install: &OrgInstall,
        email_param: &str,
    ) -> Result<ZulipUser, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let path = format!("/users/{}", urlencoding::encode(email_param));
        let resp = self
            .client
            .get(self.endpoint(install, &path))
            .basic_auth(email, Some(api_key))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            user: ZulipUser,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.user)
    }

    async fn get_subscribed_streams(
        &self,
        install: &OrgInstall,
    ) -> Result<Vec<ZulipStream>, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let resp = self
            .client
            .get(self.endpoint(install, "/users/me/subscriptions"))
            .basic_auth(email, Some(api_key))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            subscriptions: Vec<ZulipStream>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.subscriptions)
    }

    async fn register_event_queue(
        &self,
        install: &OrgInstall,
        event_types: &[&str],
    ) -> Result<EventQueueRegistration, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let event_types_json = serde_json::to_string(event_types)
            .map_err(|e| ZulipError::Invalid(format!("serialize event_types: {e}")))?;
        let form = [("event_types", event_types_json.as_str())];
        let resp = self
            .client
            .post(self.endpoint(install, "/register"))
            .basic_auth(email, Some(api_key))
            .form(&form)
            .send()
            .await?;
        Self::decode(resp).await
    }

    async fn get_events(
        &self,
        install: &OrgInstall,
        queue_id: &str,
        last_event_id: i64,
    ) -> Result<Vec<ZulipEvent>, ZulipError> {
        let email = self.bot_email(install)?;
        let api_key = self.bot_api_key(install)?;
        let resp = self
            .client
            .get(self.endpoint(install, "/events"))
            .basic_auth(email, Some(api_key))
            .query(&[
                ("queue_id", queue_id.to_string()),
                ("last_event_id", last_event_id.to_string()),
            ])
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            events: Vec<ZulipEvent>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.events)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// In-process [`ZulipApiClient`] for adapter-unit-test convenience.
/// Records every outbound call to its outbox; lets tests script
/// scripted responses for read endpoints.  State is `Arc<Mutex<…>>`
/// and the wrapper is cheap to clone.
///
/// Note: the M1 integration tests in `crates/ah-rest-server` use
/// [`RealZulipApiClient::with_base_url(wiremock_uri())`] so the full
/// HTTP path is exercised end-to-end (see the rationale in
/// [`super::mod`]).  The mock is used by the in-`ah-bot-manager`
/// adapter tests and by the dev push endpoints.
#[derive(Debug, Clone, Default)]
pub struct MockZulipApiClient {
    inner: Arc<MockState>,
}

#[derive(Debug, Default)]
struct MockState {
    stream_outbox: Mutex<Vec<SendStreamMessageCall>>,
    dm_outbox: Mutex<Vec<SendDmMessageCall>>,
    next_id: Mutex<u64>,
    users: Mutex<std::collections::HashMap<u64, ZulipUser>>,
    users_by_email: Mutex<std::collections::HashMap<String, ZulipUser>>,
    me_user: Mutex<Option<ZulipUser>>,
    streams: Mutex<Vec<ZulipStream>>,
    topics: Mutex<std::collections::HashMap<u64, Vec<ZulipTopic>>>,
    messages: Mutex<std::collections::HashMap<String, Vec<ZulipMessage>>>,
}

impl MockZulipApiClient {
    /// Construct a fresh, empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every `send_message_stream` call recorded so far.
    pub fn stream_outbox(&self) -> Vec<SendStreamMessageCall> {
        self.inner.stream_outbox.lock().expect("mock stream outbox lock").clone()
    }

    /// Snapshot of every `send_message_dm` call recorded so far.
    pub fn dm_outbox(&self) -> Vec<SendDmMessageCall> {
        self.inner.dm_outbox.lock().expect("mock dm outbox lock").clone()
    }

    /// Script a `get_user` response.
    pub fn set_user(&self, user: ZulipUser) {
        self.inner.users.lock().expect("mock users lock").insert(user.user_id, user);
    }

    /// Script a `get_user_by_email` response.
    pub fn set_user_by_email(&self, email: &str, user: ZulipUser) {
        self.inner
            .users_by_email
            .lock()
            .expect("mock users-by-email lock")
            .insert(email.to_string(), user);
    }

    /// Script the `get_user_me` response.
    pub fn set_me_user(&self, user: ZulipUser) {
        *self.inner.me_user.lock().expect("mock me_user lock") = Some(user);
    }

    /// Script the `get_streams` response.
    pub fn set_streams(&self, streams: Vec<ZulipStream>) {
        *self.inner.streams.lock().expect("mock streams lock") = streams;
    }

    /// Script the `get_topics` response for `stream_id`.
    pub fn set_topics(&self, stream_id: u64, topics: Vec<ZulipTopic>) {
        self.inner.topics.lock().expect("mock topics lock").insert(stream_id, topics);
    }

    /// Script a `get_messages` response for `narrow`.
    pub fn set_messages(&self, narrow: &str, messages: Vec<ZulipMessage>) {
        self.inner
            .messages
            .lock()
            .expect("mock messages lock")
            .insert(narrow.to_string(), messages);
    }

    fn next_id(&self) -> u64 {
        let mut counter = self.inner.next_id.lock().expect("mock id lock");
        *counter += 1;
        *counter
    }
}

#[async_trait]
impl ZulipApiClient for MockZulipApiClient {
    async fn send_message_stream(
        &self,
        install: &OrgInstall,
        stream: &str,
        topic: &str,
        content: &str,
    ) -> Result<u64, ZulipError> {
        let id = self.next_id();
        self.inner.stream_outbox.lock().expect("mock outbox lock").push(SendStreamMessageCall {
            install_id: install.id.clone(),
            stream: stream.to_string(),
            topic: topic.to_string(),
            content: content.to_string(),
        });
        Ok(id)
    }

    async fn send_message_dm(
        &self,
        install: &OrgInstall,
        to_user_ids: &[u64],
        content: &str,
    ) -> Result<u64, ZulipError> {
        let id = self.next_id();
        self.inner.dm_outbox.lock().expect("mock dm outbox lock").push(SendDmMessageCall {
            install_id: install.id.clone(),
            to_user_ids: to_user_ids.to_vec(),
            content: content.to_string(),
        });
        Ok(id)
    }

    async fn get_messages(
        &self,
        _install: &OrgInstall,
        narrow: &str,
        _num_before: u32,
    ) -> Result<Vec<ZulipMessage>, ZulipError> {
        Ok(self
            .inner
            .messages
            .lock()
            .expect("mock messages lock")
            .get(narrow)
            .cloned()
            .unwrap_or_default())
    }

    async fn get_streams(&self, _install: &OrgInstall) -> Result<Vec<ZulipStream>, ZulipError> {
        Ok(self.inner.streams.lock().expect("mock streams lock").clone())
    }

    async fn get_topics(
        &self,
        _install: &OrgInstall,
        stream_id: u64,
    ) -> Result<Vec<ZulipTopic>, ZulipError> {
        Ok(self
            .inner
            .topics
            .lock()
            .expect("mock topics lock")
            .get(&stream_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn get_user(
        &self,
        _install: &OrgInstall,
        user_id: u64,
    ) -> Result<ZulipUser, ZulipError> {
        self.inner.users.lock().expect("mock users lock").get(&user_id).cloned().ok_or_else(
            || ZulipError::Api {
                code: Some("BAD_REQUEST".to_string()),
                message: format!("user {user_id} not found"),
            },
        )
    }

    async fn get_user_me(&self, _install: &OrgInstall) -> Result<ZulipUser, ZulipError> {
        self.inner
            .me_user
            .lock()
            .expect("mock me_user lock")
            .clone()
            .ok_or_else(|| ZulipError::Api {
                code: Some("UNAUTHORIZED".to_string()),
                message: "no me_user scripted".to_string(),
            })
    }

    async fn get_user_by_email(
        &self,
        _install: &OrgInstall,
        email: &str,
    ) -> Result<ZulipUser, ZulipError> {
        self.inner
            .users_by_email
            .lock()
            .expect("mock users-by-email lock")
            .get(email)
            .cloned()
            .ok_or_else(|| ZulipError::Api {
                code: Some("BAD_REQUEST".to_string()),
                message: format!("user {email} not found"),
            })
    }

    async fn get_subscribed_streams(
        &self,
        _install: &OrgInstall,
    ) -> Result<Vec<ZulipStream>, ZulipError> {
        Ok(self.inner.streams.lock().expect("mock streams lock").clone())
    }

    async fn register_event_queue(
        &self,
        _install: &OrgInstall,
        _event_types: &[&str],
    ) -> Result<EventQueueRegistration, ZulipError> {
        Ok(EventQueueRegistration {
            queue_id: format!("mock-queue-{}", self.next_id()),
            last_event_id: 0,
        })
    }

    async fn get_events(
        &self,
        _install: &OrgInstall,
        _queue_id: &str,
        _last_event_id: i64,
    ) -> Result<Vec<ZulipEvent>, ZulipError> {
        Ok(Vec::new())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

/// Resolve the `@**<bot>**` mention string used by Zulip for the bot
/// account.  Reads from `install.extra["bot_full_name"]` when present,
/// otherwise falls back to `install.bot_handle`.  Used by M2's
/// outbound rendering helpers to ensure the bot can self-mention in
/// replies (e.g. for thread-acknowledgement nudges).
pub fn render_bot_mention(install: &OrgInstall) -> String {
    let name = install
        .extra
        .get("bot_full_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| install.bot_handle.clone());
    format!("@**{name}**")
}

impl ConversationalChannel for RealZulipApiClient {
    fn channel_type(&self) -> &str {
        ZULIP_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        // Default (no context) — SlidingWindow.  See
        // [`Self::conversation_unit_for`] for the context-aware path
        // that switches to `BoundedThread` inside a topic.
        ConversationUnit::SlidingWindow
    }
    fn conversation_unit_for(&self, ctx: Option<&ContextRef>) -> ConversationUnit {
        // Zulip is the FIRST adapter to use a context-aware unit:
        // - DM (no stream, has dm_users) → SlidingWindow.
        // - Stream + topic → BoundedThread (the topic IS the
        //   conversation).
        // - Stream without topic → SlidingWindow (rare; some realms
        //   permit "empty topic" but the unit semantics fall back to
        //   the stream-level sliding window).
        match ctx {
            Some(c) if c.topic.as_deref().map(|t| !t.is_empty()).unwrap_or(false) => {
                ConversationUnit::BoundedThread
            }
            _ => ConversationUnit::SlidingWindow,
        }
    }
    fn body_format(&self) -> BodyFormat {
        // Zulip's flavor of Markdown: `@**user**`, spoilers, math,
        // emoji.  See <https://zulip.com/help/format-your-message-using-markdown>.
        BodyFormat::Markdown
    }
    fn mention_resolution(&self) -> MentionResolution {
        // Zulip mentions are rendered `@**<bot full name>**` in the
        // Markdown source; we match on the bot handle's rendered form.
        // The dispatcher overlays the bot identity at classify time
        // (via the install metadata) — this default carries the empty
        // handle so the trait type-checks for the no-context probe.
        MentionResolution::StringMatch {
            bot_handle: String::new(),
        }
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::ApiKey
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        // Zulip's "Generic incoming" webhook integration uses a
        // shared-secret in the URL path (carried in
        // `install_metadata.webhook_secret`); no signature header.
        WebhookSignatureScheme::NoWebhook
    }
    fn bot_handle(&self) -> &str {
        // The handle is per-install (e.g. each install's bot has its
        // own `bot_full_name`); the trait-level value is empty.
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        // M1: Generic webhook from Zulip → AH.  M3 adds the EventQueue
        // long-poll supervisor as an alternative (and as the preferred
        // production transport — webhooks are simpler to onboard
        // first).
        InboundTransport::Webhook
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        // M1 stub.  M2 replaces this with the Sign-in-with-Zulip flow.
        // For DM-style binding the WebUI tells the user to send
        // `/bind <token>` as a DM to the bot.
        OnboardingStrategy::DeepLink {
            url: format!(
                "{}/#narrow/dm/{}-bot/.66bind-{jwt}",
                install
                    .extra
                    .get("platform_base_url")
                    .and_then(Value::as_str)
                    .unwrap_or(DEFAULT_ZULIP_BASE_URL),
                install
                    .extra
                    .get("bot_full_name")
                    .and_then(Value::as_str)
                    .unwrap_or("agent-harbor"),
            ),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let base = install
            .extra
            .get("platform_base_url")
            .and_then(Value::as_str)
            .map(|s| s.trim_end_matches('/').to_string())
            .unwrap_or_else(|| DEFAULT_ZULIP_BASE_URL.to_string());
        let bot = install
            .extra
            .get("bot_full_name")
            .and_then(Value::as_str)
            .unwrap_or("agent-harbor");
        format!("{base}/#narrow/dm/{bot}-bot")
    }
    fn parse_inbound(&self, raw: &Value) -> Option<InboundMessage> {
        let evt = super::events::parse_inbound(raw)?;
        let platform_chat_id = match evt.stream_id {
            Some(stream_id) => format!("{stream_id}"),
            None => format!("dm:{}", evt.sender_id),
        };
        let thread_ref = if !evt.topic.is_empty() {
            Some(evt.topic.clone())
        } else {
            None
        };
        Some(InboundMessage {
            channel_type: ZULIP_CHANNEL_TYPE.to_string(),
            platform_message_id: evt.message_id.to_string(),
            platform_chat_id,
            platform_user_id: evt.sender_id.to_string(),
            author_display: None,
            body: evt.content.clone(),
            timestamp: evt.timestamp,
            thread_ref,
        })
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        // Zulip's message id lives at `message.id` in the body; the
        // webhook handler walks the JSON.  No header-level key.
        None
    }
}

impl ConversationalChannel for MockZulipApiClient {
    fn channel_type(&self) -> &str {
        ZULIP_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }
    fn conversation_unit_for(&self, ctx: Option<&ContextRef>) -> ConversationUnit {
        match ctx {
            Some(c) if c.topic.as_deref().map(|t| !t.is_empty()).unwrap_or(false) => {
                ConversationUnit::BoundedThread
            }
            _ => ConversationUnit::SlidingWindow,
        }
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::Markdown
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::StringMatch {
            bot_handle: String::new(),
        }
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::ApiKey
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::NoWebhook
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
            url: format!("https://zulip.example/#bind/{jwt}"),
        }
    }
    fn open_user_chat_url(&self, _install: &OrgInstall) -> String {
        "https://zulip.example/#narrow/dm/bot".to_string()
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        None
    }
}

// Bring `json!` into scope only if we add helpers that use it later.
#[allow(dead_code)]
fn _json_anchor() -> Value {
    json!({})
}
