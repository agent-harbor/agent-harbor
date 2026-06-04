// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack Web API client (`SlackApiClient` trait + Real + Mock).
//!
//! Hand-rolled over `reqwest`.  The M1 surface — 8 endpoints — is far
//! smaller than `slack-morphism`'s footprint, and the per-call wire
//! format is straightforward (every endpoint is either a JSON POST or
//! a form-encoded GET, with a top-level `ok: bool` envelope).
//!
//! ## OrgInstall conventions
//!
//! Each call takes an `&OrgInstall` so the per-tenant bot token
//! (`xoxb-...`) and the base URL travel together with routing
//! metadata.  This adapter reads:
//!
//! - `install.extra["access_token"]` — the Slack `xoxb-...` token.
//! - `install.extra["team_id"]`      — the Slack workspace id.
//! - `install.extra["bot_user_id"]`  — the bot's own Slack user id.
//!   Optional; falls back to a `auth.test` call when absent.
//!
//! M2 lands the real envelope-encrypted persistence; M1's smoke test
//! and the wiremock round-trip insert these directly.
//!
//! ## Endpoints covered
//!
//! | Method                  | Slack API URL                                |
//! |-------------------------|----------------------------------------------|
//! | `post_message`          | `POST /api/chat.postMessage`                 |
//! | `post_ephemeral`        | `POST /api/chat.postEphemeral`               |
//! | `conversations_open`    | `POST /api/conversations.open`               |
//! | `users_info`            | `POST /api/users.info`                       |
//! | `users_lookup_by_email` | `POST /api/users.lookupByEmail`              |
//! | `auth_test`             | `POST /api/auth.test`                        |
//! | `conversations_history` | `GET  /api/conversations.history`            |
//! | `search_messages`       | `POST /api/search.messages`                  |

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::conversational_channel::{
    AttentionCapability, BodyFormat, ConversationUnit, ConversationalChannel, InboundTransport,
    InstallationAuthModel, MentionResolution, OnboardingStrategy, OrgInstall, SecretSource,
    WebhookSignatureScheme,
};

/// Slack-Chat M4: TTL for the `conversations.history` rate-limit cache.
///
/// Slack's non-Marketplace tier limits `conversations.history` to ~1
/// request per minute per app per workspace.  When we hit a 429, we
/// fall back to the most-recent cached response for up to 70 s — a
/// 10 s grace window over Slack's window so we don't synchronously
/// retry into the same throttle.  This is documented in the
/// "Rate-limit guard" deliverable of M4.
pub const CONVERSATIONS_HISTORY_CACHE_TTL: Duration = Duration::from_secs(70);

/// The network identifier for this adapter.
pub const SLACK_CHANNEL_TYPE: &str = "slack";

/// Default Slack Web API base URL.  Tests override via
/// [`RealSlackApiClient::with_base_url`].
pub const DEFAULT_SLACK_BASE_URL: &str = "https://slack.com/api";

/// Stub OAuth authorize URL used by M1's `user_onboarding()` impl.
/// Replaced with the real Sign-in-with-Slack URL in M2.
const SLACK_OAUTH_AUTHORIZE_STUB: &str = "https://slack.com/oauth/v2/authorize";

/// Slack OAuth token-exchange URL (referenced by
/// `InstallationAuthModel::OAuthWithRefresh`).  Wire used in M2.
const SLACK_OAUTH_TOKEN_URL: &str = "https://slack.com/api/oauth.v2.access";

/// Errors returned by the Slack adapter.
#[derive(Debug, Clone, thiserror::Error)]
pub enum SlackError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// Slack returned `ok: false`.
    #[error("Slack API error: {error}")]
    Api {
        /// Slack's `error` field (e.g. `"channel_not_found"`,
        /// `"invalid_auth"`).
        error: String,
    },
    /// Local protocol violation (missing token, malformed install).
    #[error("invalid request: {0}")]
    Invalid(String),
}

impl From<reqwest::Error> for SlackError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// Minimal Slack `User` shape used by the dispatcher.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SlackUser {
    /// Slack user id (`U…` for humans, `W…` for Enterprise Grid, `B…` for bots).
    pub id: String,
    /// Display name (`profile.display_name` falls back to `name`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Optional real name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_name: Option<String>,
    /// True when the account is a bot.
    #[serde(default)]
    pub is_bot: bool,
    /// Email when scope permits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// Result of `auth.test` — used to validate a fresh install's token
/// and resolve its `team_id` / bot `user_id`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SlackAuthTest {
    /// Slack-assigned bot user id.
    pub user_id: String,
    /// Slack-assigned team (workspace) id.
    pub team_id: String,
    /// Workspace URL.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Optional bot id (`B…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
}

/// Minimal Slack `Message` for history / search.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SlackMessage {
    /// `ts` — Slack's per-channel monotonic message id.
    pub ts: String,
    /// User who authored the message.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// Channel id.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub channel: String,
    /// Text body.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Thread parent `ts` when this is a reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
}

/// Recorded `post_message` call (used by the mock outbox).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostMessageCall {
    /// Install the call was made against (id, team_id).
    pub install_id: String,
    /// Channel id the call targeted.
    pub channel: String,
    /// Block Kit blocks the call carried (raw JSON values).
    pub blocks: Vec<serde_json::Value>,
    /// Optional `thread_ts` parent.
    pub thread_ts: Option<String>,
    /// Optional fallback text.
    pub text: Option<String>,
}

/// The 8-endpoint Slack Web API surface needed by AH's dispatcher and
/// onboarding flow.  All methods take `&OrgInstall` so the per-tenant
/// bot token + base URL travel together.  Methods are async and
/// `Send + Sync`.
#[async_trait]
pub trait SlackApiClient: Send + Sync {
    /// `chat.postMessage`.  Returns the new message's `ts`.
    async fn post_message(
        &self,
        install: &OrgInstall,
        channel: &str,
        blocks: &[serde_json::Value],
        text: Option<&str>,
        thread_ts: Option<&str>,
    ) -> Result<String, SlackError>;

    /// `chat.postEphemeral`.
    async fn post_ephemeral(
        &self,
        install: &OrgInstall,
        channel: &str,
        user: &str,
        blocks: &[serde_json::Value],
    ) -> Result<(), SlackError>;

    /// `conversations.open` — open a 1:1 IM with `user`.  Returns the IM channel id.
    async fn conversations_open(
        &self,
        install: &OrgInstall,
        user: &str,
    ) -> Result<String, SlackError>;

    /// `users.info`.
    async fn users_info(&self, install: &OrgInstall, user: &str) -> Result<SlackUser, SlackError>;

    /// `users.lookupByEmail`.
    async fn users_lookup_by_email(
        &self,
        install: &OrgInstall,
        email: &str,
    ) -> Result<SlackUser, SlackError>;

    /// `auth.test` — surface the bot's `user_id`/`team_id`.
    async fn auth_test(&self, install: &OrgInstall) -> Result<SlackAuthTest, SlackError>;

    /// `conversations.history`.
    async fn conversations_history(
        &self,
        install: &OrgInstall,
        channel: &str,
        limit: usize,
    ) -> Result<Vec<SlackMessage>, SlackError>;

    /// `search.messages`.
    async fn search_messages(
        &self,
        install: &OrgInstall,
        query: &str,
        count: usize,
    ) -> Result<Vec<SlackMessage>, SlackError>;

    /// Downcast support, mirroring the Telegram adapter's pattern.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`SlackApiClient`] that talks to `https://slack.com/api/`.
///
/// Slack-Chat M4: this client also owns a small per-channel cache for
/// `conversations.history` responses (the only Slack endpoint AH calls
/// today whose rate limit is realistic to hit under load).  Successful
/// responses are stored with their fetch timestamp; on a 429 the
/// cached value is served if it's within
/// [`CONVERSATIONS_HISTORY_CACHE_TTL`].  The agent's
/// `chat_recent_history` tool prefers the buffered `channel_messages`
/// store (the PRIMARY path) — this cache is the COLD-CACHE fallback
/// for newly-added channels that haven't buffered any traffic yet.
#[derive(Debug, Clone)]
pub struct RealSlackApiClient {
    base_url: String,
    client: reqwest::Client,
    history_cache: Arc<Mutex<std::collections::HashMap<String, ConversationsHistoryCacheEntry>>>,
}

/// One entry in [`RealSlackApiClient`]'s `conversations.history` cache.
#[derive(Debug, Clone)]
struct ConversationsHistoryCacheEntry {
    /// Fetch timestamp (monotonic).
    fetched_at: Instant,
    /// Cached messages.
    messages: Vec<SlackMessage>,
}

impl Default for RealSlackApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RealSlackApiClient {
    /// Construct a new client against the canonical Slack base URL.
    pub fn new() -> Self {
        Self {
            base_url: DEFAULT_SLACK_BASE_URL.to_string(),
            client: reqwest::Client::new(),
            history_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
        }
    }

    /// Override the base URL (used by tests pointing at a wiremock).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Cache key combining the install id and channel id so two
    /// installs that happen to share a channel id don't trample each
    /// other's caches.
    fn history_cache_key(install: &OrgInstall, channel: &str) -> String {
        format!("{}::{}", install.id, channel)
    }

    /// Look up a fresh cache entry (returns `None` when missing or
    /// past TTL).  Public for tests.
    pub fn cached_conversations_history(
        &self,
        install: &OrgInstall,
        channel: &str,
    ) -> Option<Vec<SlackMessage>> {
        let key = Self::history_cache_key(install, channel);
        let cache = self.history_cache.lock().expect("history cache lock");
        let entry = cache.get(&key)?;
        if entry.fetched_at.elapsed() <= CONVERSATIONS_HISTORY_CACHE_TTL {
            Some(entry.messages.clone())
        } else {
            None
        }
    }

    /// Insert an entry into the history cache.  Used internally on
    /// successful responses; exposed for tests that want to pre-warm
    /// the cache without driving a successful HTTP call.
    pub fn prime_conversations_history_cache(
        &self,
        install: &OrgInstall,
        channel: &str,
        messages: Vec<SlackMessage>,
    ) {
        let key = Self::history_cache_key(install, channel);
        let mut cache = self.history_cache.lock().expect("history cache lock");
        cache.insert(
            key,
            ConversationsHistoryCacheEntry {
                fetched_at: Instant::now(),
                messages,
            },
        );
    }

    fn token<'a>(&self, install: &'a OrgInstall) -> Result<&'a str, SlackError> {
        install
            .extra
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| SlackError::Invalid("OrgInstall missing access_token".to_string()))
    }

    fn endpoint(&self, method: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), method)
    }

    async fn decode<T: for<'de> Deserialize<'de>>(
        resp: reqwest::Response,
    ) -> Result<T, SlackError> {
        let bytes = resp.bytes().await?;
        let raw: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| SlackError::Http(format!("non-JSON Slack response: {e}")))?;
        let ok = raw.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if !ok {
            let error = raw
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("(no error code)")
                .to_string();
            return Err(SlackError::Api { error });
        }
        serde_json::from_value(raw)
            .map_err(|e| SlackError::Http(format!("Slack response deserialization failed: {e}")))
    }
}

use serde_json::Value;

#[async_trait]
impl SlackApiClient for RealSlackApiClient {
    async fn post_message(
        &self,
        install: &OrgInstall,
        channel: &str,
        blocks: &[serde_json::Value],
        text: Option<&str>,
        thread_ts: Option<&str>,
    ) -> Result<String, SlackError> {
        let token = self.token(install)?;
        let mut body = serde_json::json!({
            "channel": channel,
            "blocks": blocks,
        });
        if let Some(t) = text {
            body["text"] = Value::String(t.to_string());
        }
        if let Some(ts) = thread_ts {
            body["thread_ts"] = Value::String(ts.to_string());
        }
        let resp = self
            .client
            .post(self.endpoint("chat.postMessage"))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            ts: Option<String>,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.ts.unwrap_or_default())
    }

    async fn post_ephemeral(
        &self,
        install: &OrgInstall,
        channel: &str,
        user: &str,
        blocks: &[serde_json::Value],
    ) -> Result<(), SlackError> {
        let token = self.token(install)?;
        let body = serde_json::json!({
            "channel": channel,
            "user": user,
            "blocks": blocks,
        });
        let resp = self
            .client
            .post(self.endpoint("chat.postEphemeral"))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?;
        let _: Value = Self::decode(resp).await?;
        Ok(())
    }

    async fn conversations_open(
        &self,
        install: &OrgInstall,
        user: &str,
    ) -> Result<String, SlackError> {
        let token = self.token(install)?;
        let body = serde_json::json!({ "users": user });
        let resp = self
            .client
            .post(self.endpoint("conversations.open"))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Channel {
            id: String,
        }
        #[derive(Deserialize)]
        struct Resp {
            channel: Channel,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.channel.id)
    }

    async fn users_info(&self, install: &OrgInstall, user: &str) -> Result<SlackUser, SlackError> {
        let token = self.token(install)?;
        let body = serde_json::json!({ "user": user });
        let resp = self
            .client
            .post(self.endpoint("users.info"))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            user: SlackUser,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.user)
    }

    async fn users_lookup_by_email(
        &self,
        install: &OrgInstall,
        email: &str,
    ) -> Result<SlackUser, SlackError> {
        let token = self.token(install)?;
        let body = serde_json::json!({ "email": email });
        let resp = self
            .client
            .post(self.endpoint("users.lookupByEmail"))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            user: SlackUser,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.user)
    }

    async fn auth_test(&self, install: &OrgInstall) -> Result<SlackAuthTest, SlackError> {
        let token = self.token(install)?;
        let resp = self.client.post(self.endpoint("auth.test")).bearer_auth(token).send().await?;
        Self::decode(resp).await
    }

    async fn conversations_history(
        &self,
        install: &OrgInstall,
        channel: &str,
        limit: usize,
    ) -> Result<Vec<SlackMessage>, SlackError> {
        let token = self.token(install)?;
        let resp = self
            .client
            .get(self.endpoint("conversations.history"))
            .bearer_auth(token)
            .query(&[
                ("channel", channel.to_string()),
                ("limit", limit.to_string()),
            ])
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Resp {
            messages: Vec<SlackMessage>,
        }
        match Self::decode::<Resp>(resp).await {
            Ok(r) => {
                // Cache on success.
                self.prime_conversations_history_cache(install, channel, r.messages.clone());
                Ok(r.messages)
            }
            Err(SlackError::Api { error }) if error == "ratelimited" || error == "rate_limited" => {
                // Serve from cache when available and fresh.
                if let Some(cached) = self.cached_conversations_history(install, channel) {
                    tracing::info!(
                        channel = %channel,
                        install_id = %install.id,
                        "conversations.history rate-limited; serving cached response"
                    );
                    return Ok(cached);
                }
                tracing::warn!(
                    channel = %channel,
                    install_id = %install.id,
                    "conversations.history rate-limited; no cache available"
                );
                Err(SlackError::Api { error })
            }
            Err(other) => Err(other),
        }
    }

    async fn search_messages(
        &self,
        install: &OrgInstall,
        query: &str,
        count: usize,
    ) -> Result<Vec<SlackMessage>, SlackError> {
        let token = self.token(install)?;
        let body = serde_json::json!({
            "query": query,
            "count": count,
        });
        let resp = self
            .client
            .post(self.endpoint("search.messages"))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Matches {
            matches: Vec<SlackMessage>,
        }
        #[derive(Deserialize)]
        struct Resp {
            messages: Matches,
        }
        let r: Resp = Self::decode(resp).await?;
        Ok(r.messages.matches)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// In-process [`SlackApiClient`] for tests and the dev push endpoint.
///
/// State is `Arc<Mutex<…>>` and the wrapper is cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct MockSlackApiClient {
    inner: Arc<MockState>,
}

/// Recorded `post_ephemeral` call (used by the mock's `ephemerals()`
/// accessor — install id, channel, target user, blocks).
type EphemeralCall = (String, String, String, Vec<serde_json::Value>);

/// Mock `conversations.history` reply slot: either a scripted error
/// (e.g. 429) or a scripted vec.  When `None` the default path returns
/// an empty vec (M1-M3 behavior).
type HistoryReply = Result<Vec<SlackMessage>, SlackError>;

#[derive(Debug, Default)]
struct MockState {
    post_message_calls: Mutex<Vec<PostMessageCall>>,
    post_ephemeral_calls: Mutex<Vec<EphemeralCall>>,
    users_info: Mutex<std::collections::HashMap<String, SlackUser>>,
    users_by_email: Mutex<std::collections::HashMap<String, SlackUser>>,
    conv_open: Mutex<std::collections::HashMap<String, String>>, // user -> channel id
    auth_test: Mutex<Option<SlackAuthTest>>,
    history: Mutex<std::collections::HashMap<String, Vec<SlackMessage>>>,
    /// Slack-Chat M4: scripted Result-flavored history reply per
    /// channel.  Takes precedence over `history` when set.
    history_replies: Mutex<std::collections::HashMap<String, HistoryReply>>,
    /// Slack-Chat M4: count of `conversations_history` calls per
    /// channel so tests can assert the cache-fallback didn't hit the
    /// network a second time.
    history_calls: Mutex<std::collections::HashMap<String, u32>>,
    search: Mutex<std::collections::HashMap<String, Vec<SlackMessage>>>,
    next_ts: Mutex<u64>,
}

impl MockSlackApiClient {
    /// Construct a fresh, empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of every `post_message` call recorded so far.
    pub fn outbox(&self) -> Vec<PostMessageCall> {
        self.inner.post_message_calls.lock().expect("mock outbox lock").clone()
    }

    /// Snapshot of every `post_ephemeral` call.
    pub fn ephemerals(&self) -> Vec<EphemeralCall> {
        self.inner.post_ephemeral_calls.lock().expect("mock ephemeral lock").clone()
    }

    /// Script a `users.info` response.
    pub fn set_user(&self, user: SlackUser) {
        self.inner
            .users_info
            .lock()
            .expect("mock users lock")
            .insert(user.id.clone(), user);
    }

    /// Script a `users.lookupByEmail` response.
    pub fn set_user_by_email(&self, email: &str, user: SlackUser) {
        self.inner
            .users_by_email
            .lock()
            .expect("mock users-by-email lock")
            .insert(email.to_string(), user);
    }

    /// Script a `conversations.open` response.
    pub fn set_conversation_open(&self, user: &str, channel: &str) {
        self.inner
            .conv_open
            .lock()
            .expect("mock conv-open lock")
            .insert(user.to_string(), channel.to_string());
    }

    /// Script the `auth.test` reply.
    pub fn set_auth_test(&self, auth: SlackAuthTest) {
        *self.inner.auth_test.lock().expect("mock auth lock") = Some(auth);
    }

    /// Script a history response.
    pub fn set_history(&self, channel: &str, messages: Vec<SlackMessage>) {
        self.inner
            .history
            .lock()
            .expect("mock history lock")
            .insert(channel.to_string(), messages);
    }

    /// Slack-Chat M4: script a Result-flavored history response per
    /// channel.  Use this to simulate a 429 (rate limit) without
    /// touching the network:
    ///
    /// ```ignore
    /// mock.set_conversations_history_response(
    ///     "C123",
    ///     Err(SlackError::Api { error: "ratelimited".to_string() }),
    /// );
    /// ```
    pub fn set_conversations_history_response(
        &self,
        channel: &str,
        response: Result<Vec<SlackMessage>, SlackError>,
    ) {
        self.inner
            .history_replies
            .lock()
            .expect("mock history-replies lock")
            .insert(channel.to_string(), response);
    }

    /// Snapshot of the per-channel `conversations.history` call count.
    /// Used by M4 tests to assert that the rate-limit fallback didn't
    /// silently retry.
    pub fn conversations_history_calls(&self, channel: &str) -> u32 {
        *self
            .inner
            .history_calls
            .lock()
            .expect("mock history-calls lock")
            .get(channel)
            .unwrap_or(&0)
    }

    /// Script a search response.
    pub fn set_search(&self, query: &str, messages: Vec<SlackMessage>) {
        self.inner
            .search
            .lock()
            .expect("mock search lock")
            .insert(query.to_string(), messages);
    }

    fn next_ts(&self) -> String {
        let mut counter = self.inner.next_ts.lock().expect("mock ts lock");
        *counter += 1;
        format!("17000000{:02}.{:06}", *counter, *counter * 17)
    }
}

#[async_trait]
impl SlackApiClient for MockSlackApiClient {
    async fn post_message(
        &self,
        install: &OrgInstall,
        channel: &str,
        blocks: &[serde_json::Value],
        text: Option<&str>,
        thread_ts: Option<&str>,
    ) -> Result<String, SlackError> {
        let call = PostMessageCall {
            install_id: install.id.clone(),
            channel: channel.to_string(),
            blocks: blocks.to_vec(),
            thread_ts: thread_ts.map(|s| s.to_string()),
            text: text.map(|s| s.to_string()),
        };
        let ts = self.next_ts();
        self.inner.post_message_calls.lock().expect("mock outbox lock").push(call);
        Ok(ts)
    }

    async fn post_ephemeral(
        &self,
        install: &OrgInstall,
        channel: &str,
        user: &str,
        blocks: &[serde_json::Value],
    ) -> Result<(), SlackError> {
        self.inner.post_ephemeral_calls.lock().expect("mock ephemeral lock").push((
            install.id.clone(),
            channel.to_string(),
            user.to_string(),
            blocks.to_vec(),
        ));
        Ok(())
    }

    async fn conversations_open(
        &self,
        _install: &OrgInstall,
        user: &str,
    ) -> Result<String, SlackError> {
        self.inner
            .conv_open
            .lock()
            .expect("mock conv-open lock")
            .get(user)
            .cloned()
            .ok_or_else(|| SlackError::Api {
                error: "user_not_found".to_string(),
            })
    }

    async fn users_info(&self, _install: &OrgInstall, user: &str) -> Result<SlackUser, SlackError> {
        self.inner
            .users_info
            .lock()
            .expect("mock users lock")
            .get(user)
            .cloned()
            .ok_or_else(|| SlackError::Api {
                error: "user_not_found".to_string(),
            })
    }

    async fn users_lookup_by_email(
        &self,
        _install: &OrgInstall,
        email: &str,
    ) -> Result<SlackUser, SlackError> {
        self.inner
            .users_by_email
            .lock()
            .expect("mock users-by-email lock")
            .get(email)
            .cloned()
            .ok_or_else(|| SlackError::Api {
                error: "users_not_found".to_string(),
            })
    }

    async fn auth_test(&self, _install: &OrgInstall) -> Result<SlackAuthTest, SlackError> {
        self.inner.auth_test.lock().expect("mock auth lock").clone().ok_or_else(|| {
            SlackError::Api {
                error: "not_authed".to_string(),
            }
        })
    }

    async fn conversations_history(
        &self,
        _install: &OrgInstall,
        channel: &str,
        _limit: usize,
    ) -> Result<Vec<SlackMessage>, SlackError> {
        // Bump per-channel call counter so tests can assert call counts.
        {
            let mut calls = self.inner.history_calls.lock().expect("mock history-calls lock");
            *calls.entry(channel.to_string()).or_insert(0) += 1;
        }

        // Slack-Chat M4: scripted Result responses (which may carry a
        // `Err(SlackError::Api { error: "ratelimited" })`) take
        // precedence over the legacy plain `history` map.
        let scripted: Option<Result<Vec<SlackMessage>, SlackError>> = self
            .inner
            .history_replies
            .lock()
            .expect("mock history-replies lock")
            .get(channel)
            .cloned();
        if let Some(result) = scripted {
            return result;
        }

        Ok(self
            .inner
            .history
            .lock()
            .expect("mock history lock")
            .get(channel)
            .cloned()
            .unwrap_or_default())
    }

    async fn search_messages(
        &self,
        _install: &OrgInstall,
        query: &str,
        _count: usize,
    ) -> Result<Vec<SlackMessage>, SlackError> {
        Ok(self
            .inner
            .search
            .lock()
            .expect("mock search lock")
            .get(query)
            .cloned()
            .unwrap_or_default())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

impl ConversationalChannel for RealSlackApiClient {
    fn channel_type(&self) -> &str {
        SLACK_CHANNEL_TYPE
    }

    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }

    fn body_format(&self) -> BodyFormat {
        BodyFormat::SlackBlockKit
    }

    fn mention_resolution(&self) -> MentionResolution {
        // Slack publishes the bot's own user id at
        // `authorizations.0.user_id` on every event envelope; the
        // classifier compares that against the inbound message's
        // `mentions` list (populated by `events::parse_inbound`).
        MentionResolution::StructuredField {
            field_path: "authorizations.0.user_id".to_string(),
            match_value: String::new(),
        }
    }

    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::OAuthWithRefresh {
            authorize_url: SLACK_OAUTH_AUTHORIZE_STUB.to_string(),
            token_url: SLACK_OAUTH_TOKEN_URL.to_string(),
            scopes: vec![
                "chat:write".to_string(),
                "im:history".to_string(),
                "im:read".to_string(),
                "im:write".to_string(),
                "channels:history".to_string(),
                "groups:history".to_string(),
                "mpim:history".to_string(),
                "users:read".to_string(),
                "users:read.email".to_string(),
                "app_mentions:read".to_string(),
            ],
        }
    }

    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::HmacSha256 {
            header: super::signature::SLACK_SIGNATURE_HEADER.to_string(),
            secret_source: SecretSource::OrgInstall,
        }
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
        // M1 stub.  M2 replaces this with the real Sign-in-with-Slack
        // authorize URL constructed from the app's client_id + scopes
        // + a JTI-keyed state parameter.
        OnboardingStrategy::OAuthRedirect {
            url: format!("{SLACK_OAUTH_AUTHORIZE_STUB}?client_id=TODO&state={jwt}&scope=TODO"),
        }
    }

    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let team = install.extra.get("team_id").and_then(|v| v.as_str()).unwrap_or("");
        let bot_user = install.extra.get("bot_user_id").and_then(|v| v.as_str()).unwrap_or("");
        // Slack's deep-link scheme: `slack://user?team=T&id=U`.
        format!("slack://user?team={team}&id={bot_user}")
    }

    fn parse_inbound(
        &self,
        raw: &serde_json::Value,
    ) -> Option<crate::conversational_channel::InboundMessage> {
        let evt = super::events::parse_inbound(raw)?;
        Some(crate::conversational_channel::InboundMessage {
            channel_type: SLACK_CHANNEL_TYPE.to_string(),
            platform_message_id: evt.ts.clone(),
            platform_chat_id: evt.channel.clone(),
            platform_user_id: evt.user.clone(),
            author_display: None,
            body: evt.text.clone(),
            timestamp: evt.timestamp as i64,
            thread_ref: evt.thread_ts.clone(),
        })
    }
}

impl ConversationalChannel for MockSlackApiClient {
    fn channel_type(&self) -> &str {
        SLACK_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::SlackBlockKit
    }
    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::StructuredField {
            field_path: "authorizations.0.user_id".to_string(),
            match_value: String::new(),
        }
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::OAuthWithRefresh {
            authorize_url: SLACK_OAUTH_AUTHORIZE_STUB.to_string(),
            token_url: SLACK_OAUTH_TOKEN_URL.to_string(),
            scopes: vec!["chat:write".to_string()],
        }
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::HmacSha256 {
            header: super::signature::SLACK_SIGNATURE_HEADER.to_string(),
            secret_source: SecretSource::OrgInstall,
        }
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
        OnboardingStrategy::OAuthRedirect {
            url: format!("{SLACK_OAUTH_AUTHORIZE_STUB}?client_id=TODO&state={jwt}&scope=TODO"),
        }
    }
    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        let team = install.extra.get("team_id").and_then(|v| v.as_str()).unwrap_or("");
        let bot_user = install.extra.get("bot_user_id").and_then(|v| v.as_str()).unwrap_or("");
        format!("slack://user?team={team}&id={bot_user}")
    }
}
