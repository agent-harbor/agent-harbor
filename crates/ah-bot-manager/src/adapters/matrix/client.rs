// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix Client-Server API client (`MatrixApiClient` trait + Real
//! implementation).
//!
//! Hand-rolled over `reqwest`.  Matrix's REST surface is HTTPS JSON with
//! Bearer access-token authentication (`Authorization: Bearer
//! <access_token>`).  The base URL is per-install (the homeserver's
//! base URL — `https://matrix.org`, `https://chat.example.com`, or
//! `http://127.0.0.1:<port>` in tests) and resolved at call time from
//! `OrgInstall::extra["platform_base_url"]`.
//!
//! ## OrgInstall conventions (M1)
//!
//! Each call takes an `&OrgInstall`.  This adapter reads (all under
//! `install.extra` for M1; M2 promotes them to typed columns):
//!
//! - `platform_base_url` — the homeserver's base URL (REQUIRED).
//! - `access_token` — the bot's long-lived bearer token from `/login`.
//! - `bot_mxid` — the bot's fully-qualified mxid
//!   (`@ahbot:test.local`).  Populates the rendered self-mention.
//! - `device_id` — optional Matrix device id (carried for revocation
//!   accounting in M2).
//!
//! ## Endpoints covered
//!
//! | Method            | Matrix Client-Server endpoint                                            |
//! |-------------------|--------------------------------------------------------------------------|
//! | `login`           | `POST /_matrix/client/v3/login` (m.login.password)                       |
//! | `sync`            | `GET  /_matrix/client/v3/sync` (long-poll)                               |
//! | `send_message`    | `PUT  /_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn_id}`   |
//! | `join_room`       | `POST /_matrix/client/v3/rooms/{room_id}/join`                           |
//! | `leave_room`      | `POST /_matrix/client/v3/rooms/{room_id}/leave`                          |
//! | `get_user_profile`| `GET  /_matrix/client/v3/profile/{user_id}`                              |
//! | `resolve_alias`   | `GET  /_matrix/client/v3/directory/room/{alias}`                         |
//! | `get_room_members`| `GET  /_matrix/client/v3/rooms/{room_id}/members`                        |

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::conversational_channel::{
    AttentionCapability, BodyFormat, ConversationUnit, ConversationalChannel, HeaderMap,
    InboundMessage, InboundTransport, InstallationAuthModel, MentionResolution, OnboardingStrategy,
    OrgInstall, WebhookSignatureScheme,
};

/// Channel-type identifier for this adapter.
pub const MATRIX_CHANNEL_TYPE: &str = "matrix";

// ---------------------------------------------------------------------------
// Domain types
// ---------------------------------------------------------------------------

/// Errors returned by [`MatrixApiClient`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum MatrixError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// Matrix API returned a non-2xx response with an `errcode`.
    #[error("Matrix API error: {errcode:?}: {error}")]
    Api {
        /// Matrix's `errcode` field (e.g. `"M_FORBIDDEN"`,
        /// `"M_UNKNOWN_TOKEN"`), when present.
        errcode: Option<String>,
        /// Matrix's `error` field (human-readable message).
        error: String,
    },
    /// Local protocol violation (missing access token, missing base
    /// URL, malformed JSON, ...).
    #[error("invalid request: {0}")]
    Invalid(String),
}

impl From<reqwest::Error> for MatrixError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// Result of a successful `POST /_matrix/client/v3/login`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatrixLoginResponse {
    /// The bot's mxid (`@ahbot:test.local`).
    pub user_id: String,
    /// Long-lived per-device access token used for subsequent calls.
    pub access_token: String,
    /// Device id the homeserver assigned to this login.
    #[serde(default)]
    pub device_id: String,
    /// Homeserver name reported by the server (often the server_name).
    #[serde(default)]
    pub home_server: String,
}

/// Result of `GET /_matrix/client/v3/profile/{user_id}` — the bot only
/// needs the optional `displayname` and `avatar_url`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatrixUserProfile {
    /// Display name (optional in Matrix).
    #[serde(default)]
    pub displayname: String,
    /// Avatar URL (mxc:// URI, optional).
    #[serde(default)]
    pub avatar_url: String,
}

/// One room member as returned by `GET /rooms/{room_id}/members`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MatrixMember {
    /// State key — the mxid of the member.
    pub state_key: String,
    /// Membership: `"join"`, `"invite"`, `"leave"`, `"ban"`, `"knock"`.
    pub membership: String,
    /// Optional display name carried in the state event content.
    #[serde(default)]
    pub displayname: String,
}

/// Raw `/sync` response.  The fields the dispatcher needs are unwrapped
/// in [`super::events::parse_sync_response`]; this struct keeps the
/// next-batch token and the full body so callers can inspect rooms +
/// presence + account_data themselves if needed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MatrixSyncResponse {
    /// Token to pass as `since` on the NEXT `/sync` call.
    pub next_batch: String,
    /// The raw `rooms` object (with `join`, `invite`, `leave`
    /// sub-objects keyed by room id).
    #[serde(default)]
    pub rooms: Value,
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// The 8-endpoint Matrix Client-Server API surface needed by AH's
/// dispatcher and onboarding flow.  All methods take `&OrgInstall` so
/// the per-tenant access token + homeserver base URL travel together.
/// Methods are async and `Send + Sync`.
#[async_trait]
pub trait MatrixApiClient: Send + Sync {
    /// `POST /_matrix/client/v3/login` with `m.login.password`.
    /// Returns the access token + device id.  Used by the install
    /// handler to validate credentials before persisting the row.
    async fn login(
        &self,
        install: &OrgInstall,
        username: &str,
        password: &str,
    ) -> Result<MatrixLoginResponse, MatrixError>;

    /// `GET /_matrix/client/v3/sync` long-poll.
    ///
    /// - `since`: optional next-batch token from the previous call;
    ///   `None` triggers an initial sync.
    /// - `timeout_ms`: long-poll timeout (server caps at ~30 s).
    async fn sync(
        &self,
        install: &OrgInstall,
        since: Option<&str>,
        timeout_ms: u32,
    ) -> Result<MatrixSyncResponse, MatrixError>;

    /// `PUT /_matrix/client/v3/rooms/{room_id}/send/m.room.message/{txn_id}`.
    /// Returns the event_id assigned by the server.  The `html_body`
    /// argument, when non-empty, is sent as the `formatted_body` leg of
    /// the message (alongside the plain-text `body`).
    async fn send_message(
        &self,
        install: &OrgInstall,
        room_id: &str,
        body: &str,
        html_body: Option<&str>,
    ) -> Result<String, MatrixError>;

    /// `POST /_matrix/client/v3/rooms/{room_id}/join` (or `/_matrix/
    /// client/v3/join/{room_id_or_alias}` when the id is actually an
    /// alias).  Returns the joined room id.
    async fn join_room(
        &self,
        install: &OrgInstall,
        room_id: &str,
    ) -> Result<String, MatrixError>;

    /// `POST /_matrix/client/v3/rooms/{room_id}/leave`.
    async fn leave_room(
        &self,
        install: &OrgInstall,
        room_id: &str,
    ) -> Result<(), MatrixError>;

    /// `GET /_matrix/client/v3/profile/{user_id}`.
    async fn get_user_profile(
        &self,
        install: &OrgInstall,
        user_id: &str,
    ) -> Result<MatrixUserProfile, MatrixError>;

    /// `GET /_matrix/client/v3/directory/room/{alias}` — resolve a
    /// `#room:server` alias into a `!room_id:server` id.
    async fn resolve_alias(
        &self,
        install: &OrgInstall,
        alias: &str,
    ) -> Result<String, MatrixError>;

    /// `GET /_matrix/client/v3/rooms/{room_id}/members` — list the
    /// member-state events for the room.
    async fn get_room_members(
        &self,
        install: &OrgInstall,
        room_id: &str,
    ) -> Result<Vec<MatrixMember>, MatrixError>;

    /// Downcast support, mirroring the Slack/GitHub adapter pattern.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`MatrixApiClient`] talking to a real Matrix homeserver
/// (matrix.org, a self-hosted Synapse / dendrite / conduit instance, or
/// an EMS-hosted realm).  Per-install `platform_base_url` resolves the
/// URL prefix at call time.  Per-call atomic transaction ids monotonic
/// across this client instance avoid duplicate-send issues if the
/// caller retries.
#[derive(Debug)]
pub struct RealMatrixApiClient {
    client: reqwest::Client,
    /// Process-monotonic txn-id counter for PUT `/send/.../{txn_id}`.
    txn_counter: std::sync::atomic::AtomicU64,
}

impl Default for RealMatrixApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for RealMatrixApiClient {
    fn clone(&self) -> Self {
        Self {
            client: self.client.clone(),
            txn_counter: std::sync::atomic::AtomicU64::new(
                self.txn_counter.load(std::sync::atomic::Ordering::Relaxed),
            ),
        }
    }
}

impl RealMatrixApiClient {
    /// Construct a new client.
    pub fn new() -> Self {
        Self {
            // Allow long-poll sync calls to run up to 60 s.  The server
            // is supposed to return within ~30 s but we add a small
            // buffer.
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .expect("build reqwest client"),
            txn_counter: std::sync::atomic::AtomicU64::new(1),
        }
    }

    /// Resolve the per-call base URL.  The install MUST carry a
    /// `platform_base_url` in `extra`; missing → [`MatrixError::Invalid`].
    fn resolve_base_url<'a>(&self, install: &'a OrgInstall) -> Result<String, MatrixError> {
        let url = install
            .extra
            .get("platform_base_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                MatrixError::Invalid("OrgInstall missing platform_base_url in extra".to_string())
            })?;
        Ok(url.trim_end_matches('/').to_string())
    }

    /// Extract the access token from the install (or return an error if
    /// missing).  M1 carries it as plaintext in `install.extra`; M2
    /// decrypts the envelope-encrypted value before construction.
    fn access_token<'a>(&self, install: &'a OrgInstall) -> Result<&'a str, MatrixError> {
        install
            .extra
            .get("access_token")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                MatrixError::Invalid("OrgInstall missing access_token in extra".to_string())
            })
    }

    fn endpoint(&self, install: &OrgInstall, path: &str) -> Result<String, MatrixError> {
        let base = self.resolve_base_url(install)?;
        Ok(format!("{base}{path}"))
    }

    fn next_txn_id(&self) -> String {
        let n = self
            .txn_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!("ah-{n}-{}", std::process::id())
    }

    /// Decode a Matrix JSON response.  Non-2xx responses surface
    /// `errcode` + `error` as [`MatrixError::Api`]; 2xx responses
    /// deserialize the body into `T`.
    async fn decode<T: for<'de> Deserialize<'de>>(
        resp: reqwest::Response,
    ) -> Result<T, MatrixError> {
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            // Try to parse the standard `{errcode, error}` shape.
            if let Ok(raw) = serde_json::from_slice::<Value>(&bytes) {
                let errcode = raw.get("errcode").and_then(Value::as_str).map(String::from);
                let error = raw
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("(no error message)")
                    .to_string();
                return Err(MatrixError::Api { errcode, error });
            }
            return Err(MatrixError::Http(format!(
                "non-2xx Matrix response (status {status}); body not JSON"
            )));
        }
        serde_json::from_slice(&bytes).map_err(|e| {
            MatrixError::Http(format!("Matrix response deserialization failed: {e}"))
        })
    }
}

#[async_trait]
impl MatrixApiClient for RealMatrixApiClient {
    async fn login(
        &self,
        install: &OrgInstall,
        username: &str,
        password: &str,
    ) -> Result<MatrixLoginResponse, MatrixError> {
        let url = self.endpoint(install, "/_matrix/client/v3/login")?;
        let body = json!({
            "type": "m.login.password",
            "identifier": {
                "type": "m.id.user",
                "user": username,
            },
            "password": password,
        });
        let resp = self
            .client
            .post(url)
            .json(&body)
            .send()
            .await?;
        Self::decode(resp).await
    }

    async fn sync(
        &self,
        install: &OrgInstall,
        since: Option<&str>,
        timeout_ms: u32,
    ) -> Result<MatrixSyncResponse, MatrixError> {
        let token = self.access_token(install)?;
        let url = self.endpoint(install, "/_matrix/client/v3/sync")?;
        let mut query: Vec<(&str, String)> = vec![("timeout", timeout_ms.to_string())];
        if let Some(s) = since {
            if !s.is_empty() {
                query.push(("since", s.to_string()));
            }
        }
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .query(&query)
            .send()
            .await?;
        Self::decode(resp).await
    }

    async fn send_message(
        &self,
        install: &OrgInstall,
        room_id: &str,
        body: &str,
        html_body: Option<&str>,
    ) -> Result<String, MatrixError> {
        let token = self.access_token(install)?;
        let txn = self.next_txn_id();
        let path = format!(
            "/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
            urlencoding::encode(room_id),
            urlencoding::encode(&txn),
        );
        let url = self.endpoint(install, &path)?;
        let payload = match html_body {
            Some(html) if !html.is_empty() => json!({
                "msgtype": "m.text",
                "body": body,
                "format": "org.matrix.custom.html",
                "formatted_body": html,
            }),
            _ => json!({
                "msgtype": "m.text",
                "body": body,
            }),
        };
        let resp = self
            .client
            .put(url)
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            event_id: String,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.event_id)
    }

    async fn join_room(
        &self,
        install: &OrgInstall,
        room_id: &str,
    ) -> Result<String, MatrixError> {
        let token = self.access_token(install)?;
        // The `/join/{idOrAlias}` endpoint accepts BOTH room ids and
        // aliases.  Using it uniformly simplifies the auto-join path
        // (we always know the room id from the invite event).
        let path = format!(
            "/_matrix/client/v3/join/{}",
            urlencoding::encode(room_id),
        );
        let url = self.endpoint(install, &path)?;
        let resp = self
            .client
            .post(url)
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            room_id: String,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.room_id)
    }

    async fn leave_room(
        &self,
        install: &OrgInstall,
        room_id: &str,
    ) -> Result<(), MatrixError> {
        let token = self.access_token(install)?;
        let path = format!(
            "/_matrix/client/v3/rooms/{}/leave",
            urlencoding::encode(room_id),
        );
        let url = self.endpoint(install, &path)?;
        let resp = self
            .client
            .post(url)
            .bearer_auth(token)
            .json(&json!({}))
            .send()
            .await?;
        let _: serde_json::Value = Self::decode(resp).await?;
        Ok(())
    }

    async fn get_user_profile(
        &self,
        install: &OrgInstall,
        user_id: &str,
    ) -> Result<MatrixUserProfile, MatrixError> {
        let path = format!(
            "/_matrix/client/v3/profile/{}",
            urlencoding::encode(user_id),
        );
        let url = self.endpoint(install, &path)?;
        // /profile is unauthenticated for public profiles; we still pass
        // the bearer token when present so clients with private profile
        // policies work.
        let mut req = self.client.get(url);
        if let Ok(tok) = self.access_token(install) {
            req = req.bearer_auth(tok);
        }
        let resp = req.send().await?;
        Self::decode(resp).await
    }

    async fn resolve_alias(
        &self,
        install: &OrgInstall,
        alias: &str,
    ) -> Result<String, MatrixError> {
        let path = format!(
            "/_matrix/client/v3/directory/room/{}",
            urlencoding::encode(alias),
        );
        let url = self.endpoint(install, &path)?;
        let mut req = self.client.get(url);
        if let Ok(tok) = self.access_token(install) {
            req = req.bearer_auth(tok);
        }
        let resp = req.send().await?;
        #[derive(Deserialize)]
        struct Resp {
            room_id: String,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.room_id)
    }

    async fn get_room_members(
        &self,
        install: &OrgInstall,
        room_id: &str,
    ) -> Result<Vec<MatrixMember>, MatrixError> {
        let token = self.access_token(install)?;
        let path = format!(
            "/_matrix/client/v3/rooms/{}/members",
            urlencoding::encode(room_id),
        );
        let url = self.endpoint(install, &path)?;
        let resp = self
            .client
            .get(url)
            .bearer_auth(token)
            .send()
            .await?;
        // The endpoint returns `{chunk: [m.room.member state events]}`.
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            chunk: Vec<Value>,
        }
        let r: Resp = Self::decode(resp).await?;
        let mut out = Vec::with_capacity(r.chunk.len());
        for ev in r.chunk {
            let state_key = ev
                .get("state_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let content = ev.get("content");
            let membership = content
                .and_then(|c| c.get("membership"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let displayname = content
                .and_then(|c| c.get("displayname"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            out.push(MatrixMember {
                state_key,
                membership,
                displayname,
            });
        }
        Ok(out)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

impl ConversationalChannel for RealMatrixApiClient {
    fn channel_type(&self) -> &str {
        MATRIX_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        // Matrix's `m.thread` relation enables a BoundedThread-shaped
        // reply context, but M1 ships SlidingWindow only.  M3+ may
        // override per-context.
        ConversationUnit::SlidingWindow
    }
    fn body_format(&self) -> BodyFormat {
        // `m.room.message` with `msgtype = "m.text"` carries a plain-text
        // body and (optionally) an HTML `formatted_body`.  See
        // <https://spec.matrix.org/latest/client-server-api/#mtext>.
        BodyFormat::MatrixMessage
    }
    fn mention_resolution(&self) -> MentionResolution {
        // Matrix supports per-message mentions via the structured
        // `m.mentions` property.  The dispatcher overlays the bot mxid
        // at classify time (via the install metadata) — this default
        // carries the empty match_value so the trait type-checks for
        // the no-context probe.
        MentionResolution::StructuredField {
            field_path: "content.m.mentions.user_ids".to_string(),
            match_value: String::new(),
        }
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::AccessToken
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        // Matrix uses long-poll /sync, not webhooks.
        WebhookSignatureScheme::NoWebhook
    }
    fn bot_handle(&self) -> &str {
        // The handle is per-install (each install's bot has its own
        // mxid); the trait-level value is empty.
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::LongPoll
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        // M2 wires the real "DM the bot /bind <token>" flow.  M1 emits
        // a matrix.to URL deep link so the trait type-checks.
        let bot_mxid = install
            .extra
            .get("bot_mxid")
            .and_then(Value::as_str)
            .unwrap_or("@ahbot:matrix.org");
        OnboardingStrategy::DeepLink {
            url: format!("https://matrix.to/#/{bot_mxid}?bind={jwt}"),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let bot_mxid = install
            .extra
            .get("bot_mxid")
            .and_then(Value::as_str)
            .unwrap_or("@ahbot:matrix.org");
        format!("https://matrix.to/#/{bot_mxid}")
    }
    fn parse_inbound(&self, raw: &Value) -> Option<InboundMessage> {
        // Matrix events come from `/sync`, not webhooks.  The
        // dispatcher hands one event at a time to this method when it
        // wants to render a network-agnostic shape; the long-poll
        // worker delivers raw `m.room.message` events.
        let event_id = raw.get("event_id").and_then(Value::as_str)?.to_string();
        let sender = raw.get("sender").and_then(Value::as_str)?.to_string();
        let room_id = raw.get("room_id").and_then(Value::as_str)?.to_string();
        let content = raw.get("content")?;
        let body = content
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let timestamp = raw
            .get("origin_server_ts")
            .and_then(Value::as_i64)
            .map(|ms| ms / 1000)
            .unwrap_or(0);
        Some(InboundMessage {
            channel_type: MATRIX_CHANNEL_TYPE.to_string(),
            platform_message_id: event_id,
            platform_chat_id: room_id,
            platform_user_id: sender,
            author_display: None,
            body,
            timestamp,
            thread_ref: None,
        })
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        // Matrix has no webhook surface; the event_id lives in the
        // event body.
        None
    }
}
