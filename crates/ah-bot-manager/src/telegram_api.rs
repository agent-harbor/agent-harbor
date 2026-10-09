// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telegram Bot API connector abstraction.
//!
//! M2 of the Telegram-Chat initiative: lifts the reqwest-based polling +
//! send code out of `ah_core::telegram_channel::TelegramChannel` and behind
//! a thin `TelegramApiClient` trait.
//!
//! - [`RealTelegramApiClient`]: production implementation that calls
//!   `api.telegram.org` (or a configurable base URL) via reqwest.
//! - [`MockTelegramApiClient`]: in-process state machine used by L1
//!   integration tests and the dev `/api/v1/__test/telegram/push`
//!   endpoint.  Implements a scriptable inbox (`push_update`), a captured
//!   outbox (`outbox`), and webhook URL tracking.
//!
//! Schema types intentionally stay minimal — only enough fields to model
//! the round-trips the dispatcher and M2 onboarding need.  We mirror the
//! Telegram JSON shape so the wire-format pass-through test
//! (`RealTelegramApiClient` against wiremock) can assert the exact bytes
//! sent.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// Minimal Telegram `Chat` representation used by the connector layer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Chat {
    /// Telegram chat id.
    pub id: i64,
    /// Optional chat type (`"private"`, `"group"`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
}

/// Minimal `User` representation (used as `from` on inbound messages).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct User {
    /// Telegram user id.
    pub id: i64,
    /// Whether the user is a bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    /// Optional username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Optional first name (Telegram's `first_name` is technically
    /// required by the API but defensive code allows it to be absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_name: Option<String>,
    /// Optional last name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
}

/// Telegram message entity (a typed slice of the message text).
///
/// M7 (Slice 2) surfaces the subset relevant to the attention model:
/// `"mention"` (a `@username` substring whose user we don't know yet)
/// and `"text_mention"` (a substring with a resolved `user` payload).
/// All other entity types are accepted by serde but ignored by the
/// dispatcher.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageEntity {
    /// Entity type (`"mention"`, `"text_mention"`, `"hashtag"`, …).
    #[serde(rename = "type")]
    pub kind: String,
    /// Byte offset (in UTF-16 code units, per the Bot API) where the
    /// entity starts.  Carried through verbatim for completeness.
    #[serde(default)]
    pub offset: i64,
    /// Length of the entity (in UTF-16 code units).
    #[serde(default)]
    pub length: i64,
    /// For `text_mention` entities only: the resolved user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
}

/// Minimal `Message` representation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    /// Telegram-side message id.
    pub message_id: i64,
    /// Optional `from` user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<User>,
    /// Chat the message belongs to.
    pub chat: Chat,
    /// Unix timestamp.
    #[serde(default)]
    pub date: u64,
    /// Optional message text (None for non-text messages such as photos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Special entities (mentions, hashtags, URLs, …) that appear inside
    /// the text.  Empty when the message has no entities or when the
    /// payload omits the field.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<MessageEntity>,
    /// If this message is a direct reply, the message it replies to.
    /// Boxed to keep `Message`'s size finite (Telegram allows arbitrary
    /// reply nesting on the wire; we only inspect one level).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message: Option<Box<Message>>,
}

/// One member of a chat (returned by `getChatMember` / `getChatAdministrators`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMember {
    /// The user record.
    pub user: User,
    /// Member status — `"creator"`, `"administrator"`, `"member"`,
    /// `"restricted"`, `"left"`, `"kicked"`.
    #[serde(default)]
    pub status: String,
}

/// Minimal `Update` representation.  Mirrors the `getUpdates` array elements.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Update {
    /// Monotonic update id used to advance the long-poll cursor.
    pub update_id: i64,
    /// Optional inner message (None for non-message updates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<Message>,
}

/// Payload sent to `sendMessage`.  Captured verbatim by the mock outbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendMessage {
    /// Telegram chat id (rendered as string by Bot API; we preserve that).
    pub chat_id: String,
    /// Message text.
    pub text: String,
    /// Optional `parse_mode` ("HTML", "MarkdownV2", …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_mode: Option<String>,
    /// Optional `reply_to_message_id` for threaded replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<i64>,
}

/// Result of `getMe`.  Subset of the Telegram payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BotIdentity {
    /// Telegram-assigned bot user id.
    pub id: i64,
    /// Bot username (without `@`).
    pub username: String,
}

/// Webhook info returned by `getWebhookInfo`.  Trimmed to what M4 needs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct WebhookInfo {
    /// Configured webhook URL.  Empty string means "no webhook set".
    pub url: String,
    /// Whether Telegram has a valid TLS cert for the URL.
    #[serde(default)]
    pub has_custom_certificate: bool,
    /// Backlog of pending updates Telegram is buffering.
    #[serde(default)]
    pub pending_update_count: i64,
}

/// Bot administrator rights as accepted by `setMyDefaultAdministratorRights`.
///
/// Boolean flags are passed through to the Bot API verbatim.  M5 uses
/// this as the body of `PUT /api/v1/channels/{id}/privacy` so team
/// admins can configure the default admin rights their branded bot
/// requests when added to groups / channels.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatAdministratorRights {
    /// Whether the bot can be hidden from the list of admins.
    #[serde(default)]
    pub is_anonymous: bool,
    /// Access to the chat event log, get chat boost list, ignore slow mode.
    #[serde(default)]
    pub can_manage_chat: bool,
    /// Delete messages of other users.
    #[serde(default)]
    pub can_delete_messages: bool,
    /// Manage video chats.
    #[serde(default)]
    pub can_manage_video_chats: bool,
    /// Restrict, ban or unban chat members.
    #[serde(default)]
    pub can_restrict_members: bool,
    /// Add new administrators.
    #[serde(default)]
    pub can_promote_members: bool,
    /// Change chat title, photo and other settings.
    #[serde(default)]
    pub can_change_info: bool,
    /// Invite new users to the chat.
    #[serde(default)]
    pub can_invite_users: bool,
    /// Post messages in channels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_post_messages: Option<bool>,
    /// Edit messages of other users.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_edit_messages: Option<bool>,
    /// Pin messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_pin_messages: Option<bool>,
    /// Manage topics in supergroups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_manage_topics: Option<bool>,
}

/// Errors returned by Bot API operations.
#[derive(Debug, Clone, thiserror::Error)]
pub enum TelegramApiError {
    /// HTTP transport failure.
    #[error("HTTP error: {0}")]
    Http(String),
    /// Bot API returned `ok: false`.
    #[error("Bot API error (status {status}): {description}")]
    BotApi {
        /// HTTP-level status if available, else 0.
        status: u16,
        /// Description text from Telegram (`description` field).
        description: String,
    },
    /// Local protocol violation (e.g. invalid base URL).
    #[error("invalid request: {0}")]
    Invalid(String),
    /// HTTP 409 from `getUpdates` — another worker is long-polling the same
    /// bot token.  The M3 supervisor's per-bot worker treats this as a
    /// hard, unrecoverable failure: the row is flipped to `errored` and
    /// the worker exits cleanly.
    #[error("Telegram getUpdates conflict: {0}")]
    Conflict(String),
}

impl From<reqwest::Error> for TelegramApiError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err.to_string())
    }
}

/// Minimal Bot API surface the dispatcher and onboarding flow need.
///
/// All methods are async and `Send + Sync`.  Returned types use small
/// in-crate wrappers (`Update`, `Message`, `BotIdentity`, …) so the
/// dispatcher doesn't need a hard dep on a Telegram-types crate.
///
/// The trait extends `std::any::Any` indirectly via [`Self::as_any`] so
/// the dev-only `/api/v1/__test/telegram/push` endpoint can downcast a
/// trait object to the mock implementation at runtime without leaking
/// the concrete type elsewhere.  Production code must never call
/// `as_any` — it exists solely as a test-mocks escape hatch.
#[async_trait]
pub trait TelegramApiClient: Send + Sync {
    /// Downcast support for the `test-mocks` feature.  Default: returns
    /// `&()` — sufficient to make downcast attempts fail safely.
    fn as_any(&self) -> &dyn std::any::Any {
        &()
    }
    /// Long-poll for new updates.  `offset` follows the canonical Bot API
    /// semantics: pass the previous-call's last `update_id + 1` to ack
    /// already-processed updates.  `timeout_secs` is the long-poll
    /// timeout (Telegram's `timeout` query parameter).
    async fn get_updates(
        &self,
        offset: i64,
        timeout_secs: u32,
    ) -> Result<Vec<Update>, TelegramApiError>;

    /// Send a message.  Returns the Telegram-side `message_id` so callers
    /// can persist the outbound row.
    async fn send_message(&self, msg: &SendMessage) -> Result<i64, TelegramApiError>;

    /// Configure a webhook URL.  Returns `Ok(())` when Telegram accepts.
    ///
    /// When `secret_token` is `Some`, it is passed as the `secret_token`
    /// parameter to `setWebhook`; Telegram then echoes it back on every
    /// delivery in the `X-Telegram-Bot-Api-Secret-Token` header so the
    /// inbound handler can authenticate the request body itself (the
    /// URL-path secret alone is leaked by any TLS-terminating proxy / log).
    async fn set_webhook(
        &self,
        url: &str,
        secret_token: Option<&str>,
    ) -> Result<(), TelegramApiError>;

    /// Clear an active webhook.
    async fn delete_webhook(&self) -> Result<(), TelegramApiError>;

    /// `getMe` — used at supervisor startup to validate the token and
    /// surface the bot username (needed to render `t.me/<username>?start=…`).
    async fn get_me(&self) -> Result<BotIdentity, TelegramApiError>;

    /// `setMyCommands` — registers the slash-command menu shown in the
    /// Telegram UI.  Each tuple is `(command, description)`.
    async fn set_my_commands(&self, commands: &[(String, String)]) -> Result<(), TelegramApiError>;

    /// `getWebhookInfo` — useful for the supervisor to diagnose
    /// transport-related drift.
    async fn get_webhook_info(&self) -> Result<WebhookInfo, TelegramApiError>;

    /// M5: `setMyName` — change the bot's display name shown in the
    /// Telegram UI.  Used by the branded-bot profile REST surface.
    async fn set_my_name(&self, name: &str) -> Result<(), TelegramApiError>;

    /// M5: `setMyDescription` — change the long bot description shown
    /// in the "What can this bot do?" section.
    async fn set_my_description(&self, description: &str) -> Result<(), TelegramApiError>;

    /// M5: `setMyShortDescription` — change the short bot description
    /// shown on the bot's profile card.
    async fn set_my_short_description(
        &self,
        short_description: &str,
    ) -> Result<(), TelegramApiError>;

    /// M5: `setMyDefaultAdministratorRights` — change the default admin
    /// rights the bot requests when added to a group or channel.
    async fn set_my_default_administrator_rights(
        &self,
        rights: &ChatAdministratorRights,
    ) -> Result<(), TelegramApiError>;

    /// M7 Slice 2: `getChatMember` — fetch one member's record.  Used
    /// by the `chat_get_user` agent tool.
    async fn get_chat_member(
        &self,
        chat_id: i64,
        user_id: i64,
    ) -> Result<ChatMember, TelegramApiError>;

    /// M7 Slice 2: `getChatAdministrators` — list administrators of a
    /// chat.  Used by the `chat_list_room_members` agent tool.
    async fn get_chat_administrators(
        &self,
        chat_id: i64,
    ) -> Result<Vec<ChatMember>, TelegramApiError>;

    /// M7 Slice 2: `getChatMembersCount` — total members in the chat.
    /// Used as a sidecar to `getChatAdministrators` so callers can
    /// report `N admins / M members`.
    async fn get_chat_members_count(&self, chat_id: i64) -> Result<u32, TelegramApiError>;

    /// `deleteMessage` — remove a message the bot sent. Used to retract the
    /// announcement of a withdrawn feedback request
    /// (`specs/Communication-Channels.md` § "Withdrawal retracts the
    /// delivery"); see <https://core.telegram.org/bots/api#deletemessage>.
    ///
    /// The default refuses, so a client that has not implemented deletion
    /// reports it rather than pretending the message is gone.
    async fn delete_message(&self, chat_id: &str, message_id: i64) -> Result<(), TelegramApiError> {
        let _ = (chat_id, message_id);
        Err(TelegramApiError::Invalid(
            "deleteMessage is not implemented by this Telegram client".to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`TelegramApiClient`] that talks to `api.telegram.org`.
#[derive(Debug, Clone)]
pub struct RealTelegramApiClient {
    bot_token: String,
    base_url: String,
    client: reqwest::Client,
}

impl RealTelegramApiClient {
    /// Construct a new client against the canonical Bot API base URL.
    pub fn new(bot_token: impl Into<String>) -> Self {
        Self {
            bot_token: bot_token.into(),
            base_url: "https://api.telegram.org".to_string(),
            client: reqwest::Client::new(),
        }
    }

    /// Override the base URL (used by tests pointing at a wiremock).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    fn endpoint(&self, method: &str) -> String {
        format!("{}/bot{}/{method}", self.base_url, self.bot_token)
    }

    /// Decode a Bot API response of the form `{ok: bool, result: T, description?: String}`.
    async fn decode_response<T: for<'de> Deserialize<'de>>(
        resp: reqwest::Response,
    ) -> Result<T, TelegramApiError> {
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(TelegramApiError::from)?;
        let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(|e| {
            TelegramApiError::Http(format!(
                "non-JSON Bot API response (status {}): {}",
                status, e
            ))
        })?;
        let ok = raw.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        if !ok {
            let description = raw
                .get("description")
                .and_then(|d| d.as_str())
                .unwrap_or("(no description)")
                .to_string();
            return Err(TelegramApiError::BotApi {
                status: status.as_u16(),
                description,
            });
        }
        let result = raw.get("result").cloned().unwrap_or(serde_json::Value::Null);
        serde_json::from_value(result).map_err(|e| {
            TelegramApiError::Http(format!("Bot API result deserialization failed: {e}"))
        })
    }
}

#[async_trait]
impl TelegramApiClient for RealTelegramApiClient {
    async fn get_updates(
        &self,
        offset: i64,
        timeout_secs: u32,
    ) -> Result<Vec<Update>, TelegramApiError> {
        let url = self.endpoint("getUpdates");
        let resp = self
            .client
            .get(&url)
            .query(&[
                ("offset", offset.to_string()),
                ("timeout", timeout_secs.to_string()),
            ])
            .send()
            .await?;
        // M3: token-conflict guard.  When Telegram returns 409 from
        // getUpdates it means another long-poll is already running for
        // the same token.  Surface it as a dedicated variant so the
        // per-bot worker can flip the row to `errored` and exit cleanly.
        let status = resp.status();
        if status.as_u16() == 409 {
            let bytes = resp.bytes().await.map_err(TelegramApiError::from)?;
            let description = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|v| v.get("description").and_then(|d| d.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| "Conflict: terminated by other getUpdates request".to_string());
            return Err(TelegramApiError::Conflict(description));
        }
        Self::decode_response::<Vec<Update>>(resp).await
    }

    async fn send_message(&self, msg: &SendMessage) -> Result<i64, TelegramApiError> {
        let url = self.endpoint("sendMessage");
        let resp = self.client.post(&url).json(msg).send().await?;
        let value: serde_json::Value = Self::decode_response::<serde_json::Value>(resp).await?;
        // Telegram returns the full Message; we only need message_id.
        let message_id = value.get("message_id").and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(message_id)
    }

    async fn delete_message(&self, chat_id: &str, message_id: i64) -> Result<(), TelegramApiError> {
        let url = self.endpoint("deleteMessage");
        let body = serde_json::json!({ "chat_id": chat_id, "message_id": message_id });
        let resp = self.client.post(&url).json(&body).send().await?;
        // `result` is `true` on success; anything else is a refusal.
        let deleted: bool = Self::decode_response(resp).await?;
        if deleted {
            Ok(())
        } else {
            Err(TelegramApiError::Invalid(format!(
                "deleteMessage returned false for message {message_id} in chat {chat_id}"
            )))
        }
    }

    async fn set_webhook(
        &self,
        url: &str,
        secret_token: Option<&str>,
    ) -> Result<(), TelegramApiError> {
        let endpoint = self.endpoint("setWebhook");
        let mut body = serde_json::json!({ "url": url });
        if let Some(token) = secret_token {
            body["secret_token"] = serde_json::Value::String(token.to_string());
        }
        let resp = self.client.post(&endpoint).json(&body).send().await?;
        let _: serde_json::Value = Self::decode_response(resp).await?;
        Ok(())
    }

    async fn delete_webhook(&self) -> Result<(), TelegramApiError> {
        let endpoint = self.endpoint("deleteWebhook");
        let resp = self.client.post(&endpoint).send().await?;
        let _: serde_json::Value = Self::decode_response(resp).await?;
        Ok(())
    }

    async fn get_me(&self) -> Result<BotIdentity, TelegramApiError> {
        let endpoint = self.endpoint("getMe");
        let resp = self.client.get(&endpoint).send().await?;
        Self::decode_response::<BotIdentity>(resp).await
    }

    async fn set_my_commands(&self, commands: &[(String, String)]) -> Result<(), TelegramApiError> {
        let payload = serde_json::json!({
            "commands": commands
                .iter()
                .map(|(c, d)| serde_json::json!({"command": c, "description": d}))
                .collect::<Vec<_>>(),
        });
        let endpoint = self.endpoint("setMyCommands");
        let resp = self.client.post(&endpoint).json(&payload).send().await?;
        let _: serde_json::Value = Self::decode_response(resp).await?;
        Ok(())
    }

    async fn get_webhook_info(&self) -> Result<WebhookInfo, TelegramApiError> {
        let endpoint = self.endpoint("getWebhookInfo");
        let resp = self.client.get(&endpoint).send().await?;
        Self::decode_response::<WebhookInfo>(resp).await
    }

    async fn set_my_name(&self, name: &str) -> Result<(), TelegramApiError> {
        let endpoint = self.endpoint("setMyName");
        let resp = self
            .client
            .post(&endpoint)
            .json(&serde_json::json!({ "name": name }))
            .send()
            .await?;
        let _: serde_json::Value = Self::decode_response(resp).await?;
        Ok(())
    }

    async fn set_my_description(&self, description: &str) -> Result<(), TelegramApiError> {
        let endpoint = self.endpoint("setMyDescription");
        let resp = self
            .client
            .post(&endpoint)
            .json(&serde_json::json!({ "description": description }))
            .send()
            .await?;
        let _: serde_json::Value = Self::decode_response(resp).await?;
        Ok(())
    }

    async fn set_my_short_description(
        &self,
        short_description: &str,
    ) -> Result<(), TelegramApiError> {
        let endpoint = self.endpoint("setMyShortDescription");
        let resp = self
            .client
            .post(&endpoint)
            .json(&serde_json::json!({ "short_description": short_description }))
            .send()
            .await?;
        let _: serde_json::Value = Self::decode_response(resp).await?;
        Ok(())
    }

    async fn set_my_default_administrator_rights(
        &self,
        rights: &ChatAdministratorRights,
    ) -> Result<(), TelegramApiError> {
        let endpoint = self.endpoint("setMyDefaultAdministratorRights");
        let resp = self
            .client
            .post(&endpoint)
            .json(&serde_json::json!({ "rights": rights }))
            .send()
            .await?;
        let _: serde_json::Value = Self::decode_response(resp).await?;
        Ok(())
    }

    async fn get_chat_member(
        &self,
        chat_id: i64,
        user_id: i64,
    ) -> Result<ChatMember, TelegramApiError> {
        let endpoint = self.endpoint("getChatMember");
        let resp = self
            .client
            .get(&endpoint)
            .query(&[
                ("chat_id", chat_id.to_string()),
                ("user_id", user_id.to_string()),
            ])
            .send()
            .await?;
        Self::decode_response::<ChatMember>(resp).await
    }

    async fn get_chat_administrators(
        &self,
        chat_id: i64,
    ) -> Result<Vec<ChatMember>, TelegramApiError> {
        let endpoint = self.endpoint("getChatAdministrators");
        let resp = self
            .client
            .get(&endpoint)
            .query(&[("chat_id", chat_id.to_string())])
            .send()
            .await?;
        Self::decode_response::<Vec<ChatMember>>(resp).await
    }

    async fn get_chat_members_count(&self, chat_id: i64) -> Result<u32, TelegramApiError> {
        let endpoint = self.endpoint("getChatMembersCount");
        let resp = self
            .client
            .get(&endpoint)
            .query(&[("chat_id", chat_id.to_string())])
            .send()
            .await?;
        Self::decode_response::<u32>(resp).await
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl for Telegram
// ---------------------------------------------------------------------------

use crate::conversational_channel::{
    AttentionCapability, BodyFormat, ConversationUnit, ConversationalChannel, InboundTransport,
    InstallationAuthModel, MentionResolution, OnboardingStrategy, OrgInstall,
    WebhookSignatureScheme,
};

/// Network identifier for the Telegram adapter — used by every
/// `ConversationalChannel::channel_type()` impl.
pub const TELEGRAM_CHANNEL_TYPE: &str = "telegram";

/// Public base URL used to compose `t.me/<bot>` deep links.  Stored as a
/// constant so the M6 trait impl below is keyboard-deterministic for
/// the doctest.
const TELEGRAM_PUBLIC_BASE: &str = "https://t.me";

impl ConversationalChannel for RealTelegramApiClient {
    fn channel_type(&self) -> &str {
        TELEGRAM_CHANNEL_TYPE
    }

    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }

    fn body_format(&self) -> BodyFormat {
        BodyFormat::MarkdownV2
    }

    fn mention_resolution(&self) -> MentionResolution {
        // Telegram's mention model uses entity lists in the message
        // payload (`@username` entities).  Direct messages don't need
        // mentioning; the dispatcher special-cases DMs separately.
        MentionResolution::EntityList
    }

    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::BotToken
    }

    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::SecretInPath
    }

    fn bot_handle(&self) -> &str {
        // The real client doesn't carry the username — it must fetch it
        // dynamically via `getMe`.  Callers that need the handle for
        // routing pass an `OrgInstall` whose `bot_handle` is populated;
        // this accessor exists to satisfy the trait shape for telemetry
        // / logging and returns the empty string here.
        ""
    }

    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::LongPoll
    }

    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }

    fn user_onboarding(&self, install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        // `t.me/<bot>?start=<jwt>` is the canonical Telegram deep-link
        // form.  The `?start=<payload>` query becomes the argument to
        // the bot's `/start <payload>` command on the user side.
        OnboardingStrategy::DeepLink {
            url: format!("{TELEGRAM_PUBLIC_BASE}/{}?start={jwt}", install.bot_handle),
        }
    }

    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        format!("{TELEGRAM_PUBLIC_BASE}/{}", install.bot_handle)
    }
}

// ---------------------------------------------------------------------------
// Mock implementation
// ---------------------------------------------------------------------------

/// In-process [`TelegramApiClient`] for tests and the dev push endpoint.
///
/// State machine:
/// * `inbox`: a FIFO of `Update`s scripted via [`Self::push_update`].
///   `get_updates` drains all updates with `update_id >= offset`.
/// * `outbox`: every `send_message` payload, in order.
/// * `webhook_url`: tracks the last `set_webhook` URL (None after delete).
/// * `identity`: optional override for `get_me()`; defaults to a stub.
///
/// Cheap to clone (everything is `Arc<Mutex<…>>`).
#[derive(Debug, Clone, Default)]
pub struct MockTelegramApiClient {
    inner: Arc<MockState>,
}

#[derive(Debug, Default)]
struct MockState {
    inbox: Mutex<Vec<Update>>,
    outbox: Mutex<Vec<SendMessage>>,
    webhook_url: Mutex<Option<String>>,
    /// Last `secret_token` passed to `set_webhook` (echoed by Telegram
    /// in the `X-Telegram-Bot-Api-Secret-Token` header on deliveries).
    webhook_secret_token: Mutex<Option<String>>,
    identity: Mutex<Option<BotIdentity>>,
    commands: Mutex<Vec<(String, String)>>,
    /// Scripted errors to return from the next `get_updates` calls.  Tests
    /// use this (via [`MockTelegramApiClient::set_next_get_updates_error`])
    /// to exercise error paths such as the M3 token-conflict guard
    /// (HTTP 409 → [`TelegramApiError::Conflict`]).
    next_get_updates_errors: Mutex<std::collections::VecDeque<TelegramApiError>>,
    /// M5: every `set_my_name` payload, captured in order.
    name_calls: Mutex<Vec<String>>,
    /// M5: every `set_my_description` payload, captured in order.
    description_calls: Mutex<Vec<String>>,
    /// M5: every `set_my_short_description` payload, captured in order.
    short_description_calls: Mutex<Vec<String>>,
    /// M5: every `set_my_default_administrator_rights` payload, in order.
    default_admin_rights_calls: Mutex<Vec<ChatAdministratorRights>>,
    /// M7 Slice 2: scripted `getChatMember` responses keyed by
    /// `(chat_id, user_id)`.
    chat_members: Mutex<std::collections::HashMap<(i64, i64), ChatMember>>,
    /// M7 Slice 2: scripted `getChatAdministrators` responses keyed by `chat_id`.
    chat_administrators: Mutex<std::collections::HashMap<i64, Vec<ChatMember>>>,
    /// M7 Slice 2: scripted `getChatMembersCount` responses keyed by `chat_id`.
    chat_members_count: Mutex<std::collections::HashMap<i64, u32>>,
    /// Every `delete_message` call, as `(chat_id, message_id)`, in order.
    deleted: Mutex<Vec<(String, i64)>>,
}

impl MockTelegramApiClient {
    /// Construct a fresh, empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one `Update` to the mock's inbox.  Picked up by the next
    /// `get_updates` call whose `offset <= update_id`.
    pub fn push_update(&self, update: Update) {
        self.inner.inbox.lock().expect("mock inbox lock").push(update);
    }

    /// Snapshot of every `send_message` payload received so far.
    pub fn outbox(&self) -> Vec<SendMessage> {
        self.inner.outbox.lock().expect("mock outbox lock").clone()
    }

    /// Every `delete_message` call captured so far, as `(chat_id, message_id)`.
    pub fn deleted_messages(&self) -> Vec<(String, i64)> {
        self.inner.deleted.lock().expect("mock deleted lock").clone()
    }

    /// Drain the outbox, returning every captured `send_message` payload.
    pub fn drain_outbox(&self) -> Vec<SendMessage> {
        std::mem::take(&mut *self.inner.outbox.lock().expect("mock outbox lock"))
    }

    /// Current webhook URL (None if no webhook configured).
    pub fn webhook_url(&self) -> Option<String> {
        self.inner.webhook_url.lock().expect("mock webhook lock").clone()
    }

    /// Last `secret_token` passed to `set_webhook` (None if unset or
    /// after a `delete_webhook`).
    pub fn webhook_secret_token(&self) -> Option<String> {
        self.inner
            .webhook_secret_token
            .lock()
            .expect("mock webhook secret lock")
            .clone()
    }

    /// Override what `get_me()` returns.
    pub fn set_identity(&self, identity: BotIdentity) {
        *self.inner.identity.lock().expect("mock identity lock") = Some(identity);
    }

    /// Snapshot of every `set_my_commands` payload.
    pub fn commands(&self) -> Vec<(String, String)> {
        self.inner.commands.lock().expect("mock commands lock").clone()
    }

    /// Script the next [`Self::get_updates`] call to return the given error
    /// instead of draining the inbox.  Queued errors are consumed FIFO; one
    /// call to `get_updates` pops at most one error.  M3's token-conflict
    /// guard test pushes a [`TelegramApiError::Conflict`] here to drive the
    /// per-bot worker's 409 path.
    pub fn set_next_get_updates_error(&self, err: TelegramApiError) {
        self.inner
            .next_get_updates_errors
            .lock()
            .expect("mock errors lock")
            .push_back(err);
    }

    /// M5: snapshot of every `set_my_name` payload received so far.
    pub fn name_calls(&self) -> Vec<String> {
        self.inner.name_calls.lock().expect("mock name calls lock").clone()
    }

    /// M5: snapshot of every `set_my_description` payload received so far.
    pub fn description_calls(&self) -> Vec<String> {
        self.inner
            .description_calls
            .lock()
            .expect("mock description calls lock")
            .clone()
    }

    /// M5: snapshot of every `set_my_short_description` payload received so far.
    pub fn short_description_calls(&self) -> Vec<String> {
        self.inner
            .short_description_calls
            .lock()
            .expect("mock short description calls lock")
            .clone()
    }

    /// M5: snapshot of every `set_my_default_administrator_rights` payload received so far.
    pub fn default_admin_rights_calls(&self) -> Vec<ChatAdministratorRights> {
        self.inner
            .default_admin_rights_calls
            .lock()
            .expect("mock default admin rights calls lock")
            .clone()
    }

    /// M7 Slice 2: register a single `(chat_id, user)` mapping that
    /// `get_chat_member` will return.  Tests seed expectations via this.
    pub fn set_chat_member(&self, chat_id: i64, member: ChatMember) {
        let user_id = member.user.id;
        self.inner
            .chat_members
            .lock()
            .expect("mock chat_members lock")
            .insert((chat_id, user_id), member);
    }

    /// M7 Slice 2: register the full member list returned by
    /// `get_chat_administrators(chat_id)`.  Tests seed expectations via this.
    /// Also pre-populates `get_chat_member` lookups for each listed user.
    pub fn set_chat_administrators(&self, chat_id: i64, members: Vec<ChatMember>) {
        {
            let mut by_user = self.inner.chat_members.lock().expect("mock chat_members lock");
            for m in &members {
                by_user.insert((chat_id, m.user.id), m.clone());
            }
        }
        self.inner
            .chat_administrators
            .lock()
            .expect("mock chat_administrators lock")
            .insert(chat_id, members);
    }

    /// M7 Slice 2: register the total-member-count that
    /// `get_chat_members_count(chat_id)` returns.
    pub fn set_chat_members_count(&self, chat_id: i64, count: u32) {
        self.inner
            .chat_members_count
            .lock()
            .expect("mock chat_members_count lock")
            .insert(chat_id, count);
    }
}

#[async_trait]
impl TelegramApiClient for MockTelegramApiClient {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    async fn get_updates(
        &self,
        offset: i64,
        _timeout_secs: u32,
    ) -> Result<Vec<Update>, TelegramApiError> {
        // Scripted-error escape hatch: tests can queue errors via
        // `set_next_get_updates_error` to drive paths like the M3
        // token-conflict guard (HTTP 409 → TelegramApiError::Conflict).
        let scripted =
            self.inner.next_get_updates_errors.lock().expect("mock errors lock").pop_front();
        if let Some(err) = scripted {
            return Err(err);
        }
        // Telegram's getUpdates semantics: returning N updates implicitly
        // acks every update_id < (N-th update_id + 1) when the next call
        // uses that offset.  In our mock we simply return every update
        // whose update_id >= offset, and drop the rest from the queue.
        let delivered = {
            let mut inbox = self.inner.inbox.lock().expect("mock inbox lock");
            let mut delivered = Vec::new();
            inbox.retain(|update| {
                if update.update_id >= offset {
                    delivered.push(update.clone());
                    false
                } else {
                    // Already past offset — drop it.
                    false
                }
            });
            delivered
        };
        if delivered.is_empty() {
            // Long-poll semantics: a real getUpdates with timeout > 0 blocks
            // for several seconds waiting for new updates.  In the mock,
            // yield briefly so the polling task does not busy-spin and
            // starve `push_update` from acquiring the inbox lock.  10ms is
            // long enough to avoid CPU starvation and short enough that
            // tests pushing updates see them surface within ~one tick.
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        Ok(delivered)
    }

    async fn send_message(&self, msg: &SendMessage) -> Result<i64, TelegramApiError> {
        let mut outbox = self.inner.outbox.lock().expect("mock outbox lock");
        let id = (outbox.len() as i64) + 1;
        outbox.push(msg.clone());
        Ok(id)
    }

    async fn delete_message(&self, chat_id: &str, message_id: i64) -> Result<(), TelegramApiError> {
        self.inner
            .deleted
            .lock()
            .expect("mock deleted lock")
            .push((chat_id.to_string(), message_id));
        Ok(())
    }

    async fn set_webhook(
        &self,
        url: &str,
        secret_token: Option<&str>,
    ) -> Result<(), TelegramApiError> {
        *self.inner.webhook_url.lock().expect("mock webhook lock") = Some(url.to_string());
        *self.inner.webhook_secret_token.lock().expect("mock webhook secret lock") =
            secret_token.map(str::to_string);
        Ok(())
    }

    async fn delete_webhook(&self) -> Result<(), TelegramApiError> {
        *self.inner.webhook_url.lock().expect("mock webhook lock") = None;
        *self.inner.webhook_secret_token.lock().expect("mock webhook secret lock") = None;
        Ok(())
    }

    async fn get_me(&self) -> Result<BotIdentity, TelegramApiError> {
        Ok(self
            .inner
            .identity
            .lock()
            .expect("mock identity lock")
            .clone()
            .unwrap_or_else(|| BotIdentity {
                id: 1,
                username: "MockAgentHarborBot".to_string(),
            }))
    }

    async fn set_my_commands(&self, commands: &[(String, String)]) -> Result<(), TelegramApiError> {
        *self.inner.commands.lock().expect("mock commands lock") = commands.to_vec();
        Ok(())
    }

    async fn get_webhook_info(&self) -> Result<WebhookInfo, TelegramApiError> {
        Ok(WebhookInfo {
            url: self.webhook_url().unwrap_or_default(),
            ..Default::default()
        })
    }

    async fn set_my_name(&self, name: &str) -> Result<(), TelegramApiError> {
        self.inner
            .name_calls
            .lock()
            .expect("mock name calls lock")
            .push(name.to_string());
        Ok(())
    }

    async fn set_my_description(&self, description: &str) -> Result<(), TelegramApiError> {
        self.inner
            .description_calls
            .lock()
            .expect("mock description calls lock")
            .push(description.to_string());
        Ok(())
    }

    async fn set_my_short_description(
        &self,
        short_description: &str,
    ) -> Result<(), TelegramApiError> {
        self.inner
            .short_description_calls
            .lock()
            .expect("mock short description calls lock")
            .push(short_description.to_string());
        Ok(())
    }

    async fn set_my_default_administrator_rights(
        &self,
        rights: &ChatAdministratorRights,
    ) -> Result<(), TelegramApiError> {
        self.inner
            .default_admin_rights_calls
            .lock()
            .expect("mock default admin rights calls lock")
            .push(rights.clone());
        Ok(())
    }

    async fn get_chat_member(
        &self,
        chat_id: i64,
        user_id: i64,
    ) -> Result<ChatMember, TelegramApiError> {
        let by_user = self.inner.chat_members.lock().expect("mock chat_members lock");
        by_user
            .get(&(chat_id, user_id))
            .cloned()
            .ok_or_else(|| TelegramApiError::BotApi {
                status: 400,
                description: format!("user {user_id} not found in chat {chat_id}"),
            })
    }

    async fn get_chat_administrators(
        &self,
        chat_id: i64,
    ) -> Result<Vec<ChatMember>, TelegramApiError> {
        let admins = self.inner.chat_administrators.lock().expect("mock chat_administrators lock");
        Ok(admins.get(&chat_id).cloned().unwrap_or_default())
    }

    async fn get_chat_members_count(&self, chat_id: i64) -> Result<u32, TelegramApiError> {
        let counts = self.inner.chat_members_count.lock().expect("mock chat_members_count lock");
        Ok(counts.get(&chat_id).copied().unwrap_or(0))
    }
}

// The mock also satisfies the network-agnostic
// `ConversationalChannel` contract — handy for tests that need to
// hand a Telegram channel to dispatcher code which will soon consume
// the trait directly (M7+).  Behaves identically to the real client
// for the metadata methods.
impl ConversationalChannel for MockTelegramApiClient {
    fn channel_type(&self) -> &str {
        TELEGRAM_CHANNEL_TYPE
    }

    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }

    fn body_format(&self) -> BodyFormat {
        BodyFormat::MarkdownV2
    }

    fn mention_resolution(&self) -> MentionResolution {
        MentionResolution::EntityList
    }

    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::BotToken
    }

    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::SecretInPath
    }

    fn bot_handle(&self) -> &str {
        ""
    }

    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::LongPoll
    }

    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }

    fn user_onboarding(&self, install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        OnboardingStrategy::DeepLink {
            url: format!("{TELEGRAM_PUBLIC_BASE}/{}?start={jwt}", install.bot_handle),
        }
    }

    fn open_user_chat_url(&self, install: &OrgInstall) -> String {
        format!("{TELEGRAM_PUBLIC_BASE}/{}", install.bot_handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `mock_telegram_api_client_inbox_outbox` — pushed updates surface
    /// via `get_updates`; sent messages land in the outbox; webhook URL
    /// set/cleared round-trips.
    #[tokio::test]
    async fn mock_telegram_api_client_inbox_outbox() {
        let mock = MockTelegramApiClient::new();

        // Empty inbox returns no updates.
        let drained = mock.get_updates(0, 1).await.expect("get_updates");
        assert!(drained.is_empty(), "empty inbox must surface no updates");

        // Push two scripted updates with monotonic update_ids.
        mock.push_update(Update {
            update_id: 10,
            message: Some(Message {
                message_id: 100,
                from: Some(User {
                    id: 1,
                    is_bot: Some(false),
                    username: Some("alice".to_string()),
                    ..Default::default()
                }),
                chat: Chat {
                    id: 42,
                    r#type: Some("private".to_string()),
                },
                date: 1700000000,
                text: Some("hello".to_string()),
                ..Default::default()
            }),
        });
        mock.push_update(Update {
            update_id: 11,
            message: Some(Message {
                message_id: 101,
                from: Some(User {
                    id: 2,
                    is_bot: Some(false),
                    username: Some("bob".to_string()),
                    ..Default::default()
                }),
                chat: Chat {
                    id: 42,
                    r#type: Some("private".to_string()),
                },
                date: 1700000001,
                text: Some("world".to_string()),
                ..Default::default()
            }),
        });

        let drained = mock.get_updates(0, 1).await.expect("get_updates");
        assert_eq!(drained.len(), 2, "both queued updates surface");
        assert_eq!(drained[0].update_id, 10);
        assert_eq!(drained[1].update_id, 11);
        // After draining, the inbox should be empty.
        let drained_again = mock.get_updates(0, 1).await.expect("get_updates");
        assert!(
            drained_again.is_empty(),
            "second call after drain must be empty"
        );

        // Send a message; outbox must capture it verbatim.
        let payload = SendMessage {
            chat_id: "42".to_string(),
            text: "ack".to_string(),
            parse_mode: Some("HTML".to_string()),
            reply_to_message_id: Some(100),
        };
        let msg_id = mock.send_message(&payload).await.expect("send_message");
        assert!(msg_id > 0, "send_message must return a positive id");
        let outbox = mock.outbox();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0], payload);

        // Webhook set/clear round-trip.
        assert!(mock.webhook_url().is_none());
        mock.set_webhook("https://example.test/wh", None).await.expect("set_webhook");
        assert_eq!(
            mock.webhook_url().as_deref(),
            Some("https://example.test/wh")
        );
        let info = mock.get_webhook_info().await.expect("get_webhook_info");
        assert_eq!(info.url, "https://example.test/wh");
        mock.delete_webhook().await.expect("delete_webhook");
        assert!(mock.webhook_url().is_none());

        // get_me defaults to a stub identity when unset.
        let me = mock.get_me().await.expect("get_me");
        assert_eq!(me.username, "MockAgentHarborBot");

        // set_my_commands captures everything.
        let cmds = vec![
            ("start".to_string(), "Begin onboarding".to_string()),
            ("help".to_string(), "Show help".to_string()),
        ];
        mock.set_my_commands(&cmds).await.expect("set_my_commands");
        assert_eq!(mock.commands(), cmds);
    }
}
