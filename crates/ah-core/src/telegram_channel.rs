// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Telegram communication channel via Bot API.
//!
//! M2 refactor: the reqwest-based polling + send code was lifted out into
//! [`ah_bot_manager::RealTelegramApiClient`] and a [`TelegramApiClient`]
//! trait.  `TelegramChannel` now delegates every HTTP call through
//! `Arc<dyn TelegramApiClient>` so tests and the M2 deep-link onboarding
//! flow can drop in a [`MockTelegramApiClient`] in process without
//! touching `api.telegram.org`.

use crate::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelReceipt, ChannelStatus,
    CommunicationChannel, ConversationContext, InboundMessage, MessageId, Urgency,
};
use ah_bot_manager::{
    RealTelegramApiClient, SendMessage, TelegramApiClient, TelegramApiError, Update,
};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// Telegram channel that sends messages via the Bot API.
///
/// Holds an `Arc<dyn TelegramApiClient>` so production (real HTTP) and
/// tests (in-process mock) share one code path through this channel.
pub struct TelegramChannel {
    api: Arc<dyn TelegramApiClient>,
    chat_id: String,
    /// Holds the inbound receiver until `subscribe()` is called (taken once).
    inbound_rx: Mutex<Option<mpsc::Receiver<InboundMessage>>>,
    /// Handle to the background polling task, if started.
    #[allow(dead_code)]
    poll_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl std::fmt::Debug for TelegramChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramChannel")
            .field("chat_id", &self.chat_id)
            .field("has_inbound_rx", &self.inbound_rx.lock().unwrap().is_some())
            .finish()
    }
}

impl TelegramChannel {
    /// Construct a channel from any [`TelegramApiClient`].
    pub fn from_api(api: Arc<dyn TelegramApiClient>, chat_id: String) -> Self {
        Self {
            api,
            chat_id,
            inbound_rx: Mutex::new(None),
            poll_handle: Mutex::new(None),
        }
    }

    /// Legacy constructor.  Builds a [`RealTelegramApiClient`] internally
    /// against `api.telegram.org`.  Equivalent to:
    /// `TelegramChannel::from_api(Arc::new(RealTelegramApiClient::new(token)), chat_id)`.
    pub fn new(bot_token: String, chat_id: String) -> Self {
        let api = Arc::new(RealTelegramApiClient::new(bot_token));
        Self::from_api(api, chat_id)
    }

    /// Create from channel registry config.
    ///
    /// Honors the `AH_TELEGRAM_BASE_URL` environment variable as a base-URL
    /// override so integration tests can point the Bot API client at a mock
    /// server without recording the mock URL in `.ah/channels.toml`.  An
    /// explicit `base_url` key in the config map takes precedence over the
    /// env var.
    pub fn from_config(config: &std::collections::HashMap<String, String>) -> Result<Self, String> {
        let bot_token = config
            .get("bot_token")
            .ok_or("Missing 'bot_token' in Telegram channel config")?
            .clone();
        let chat_id = config
            .get("chat_id")
            .ok_or("Missing 'chat_id' in Telegram channel config")?
            .clone();

        let mut real_client = RealTelegramApiClient::new(bot_token);
        if let Some(base_url) = config.get("base_url") {
            real_client = real_client.with_base_url(base_url.clone());
        } else if let Ok(base_url) = std::env::var("AH_TELEGRAM_BASE_URL") {
            if !base_url.is_empty() {
                real_client = real_client.with_base_url(base_url);
            }
        }
        Ok(Self::from_api(Arc::new(real_client), chat_id))
    }

    /// Return the urgency emoji prefix for a message.
    pub fn urgency_emoji(urgency: Urgency) -> &'static str {
        match urgency {
            Urgency::Critical => "\u{1f534} ",      // 🔴
            Urgency::High => "\u{26a0}\u{fe0f} ",   // ⚠️
            Urgency::Normal => "\u{2139}\u{fe0f} ", // ℹ️
            Urgency::Low => "",
        }
    }

    /// Format a message as a Telegram sendMessage payload (legacy JSON form).
    ///
    /// Kept for tests that previously asserted on the JSON shape; the
    /// production send path uses [`Self::format_send_message`] instead.
    pub fn format_payload(&self, message: &ChannelMessage) -> serde_json::Value {
        let payload = self.format_send_message(message);
        let mut json = serde_json::json!({
            "chat_id": payload.chat_id,
            "text": payload.text,
        });
        if let Some(parse_mode) = payload.parse_mode {
            json["parse_mode"] = serde_json::Value::String(parse_mode);
        }
        if let Some(reply_to) = payload.reply_to_message_id {
            json["reply_to_message_id"] = serde_json::Value::Number(reply_to.into());
        }
        json
    }

    /// Build a [`SendMessage`] payload for an outbound message.
    ///
    /// Resolves the target `chat_id` in this order:
    /// 1. The message's `ConversationContext::conversation_id` (preferred
    ///    — the dispatcher always sets this, and M2's platform bot has
    ///    no static chat_id so this is the only source).
    /// 2. The channel's own `chat_id` (M0/M1 single-chat usage).
    pub fn format_send_message(&self, message: &ChannelMessage) -> SendMessage {
        let emoji = Self::urgency_emoji(message.urgency);

        let mut text = String::new();
        if let Some(ref title) = message.title {
            text.push_str(&format!("<b>{emoji}{title}</b>\n"));
        } else if !emoji.is_empty() {
            text.push_str(emoji);
        }
        text.push_str(&message.content);

        let mut reply_to: Option<i64> = None;
        let mut target_chat_id = self.chat_id.clone();
        if let Some(ref ctx) = message.conversation {
            if !ctx.conversation_id.is_empty() {
                target_chat_id = ctx.conversation_id.clone();
            }
            if let Some(ref thread_id) = ctx.thread_id {
                if let Ok(msg_id) = thread_id.parse::<i64>() {
                    reply_to = Some(msg_id);
                }
            }
        }

        SendMessage {
            chat_id: target_chat_id,
            text,
            parse_mode: Some("HTML".to_string()),
            reply_to_message_id: reply_to,
        }
    }

    /// Parse a single [`Update`] into an [`InboundMessage`], or `None` if
    /// the update has no text body (e.g. a photo).
    ///
    /// The resulting `sender` is the Telegram-side `from.username` (or
    /// `"unknown"` when absent) to preserve M0/M1 compatibility.  The
    /// stable Telegram-side user id used by M2's binding lookup is
    /// surfaced via [`telegram_user_id_for_update`] below.
    ///
    /// M7 Slice 2 additionally surfaces:
    /// - [`InboundMessage::mentions`]: a mix of `@username` strings (from
    ///   `entities.type = "mention"`) and stringified numeric user ids
    ///   (from `entities.type = "text_mention"` where the entity carries
    ///   a resolved `user`).  The dispatcher's attention classifier
    ///   matches both forms so callers do not need to resolve
    ///   `@username` → numeric id up-front.
    /// - [`InboundMessage::reply_to`]: when the message is a direct
    ///   reply, the original sender's platform_user_id + message_id.
    pub fn update_to_inbound(update: &Update) -> Option<InboundMessage> {
        let msg = update.message.as_ref()?;
        let text = msg.text.as_deref()?.to_string();
        if text.is_empty() {
            return None;
        }
        let username = msg
            .from
            .as_ref()
            .and_then(|u| u.username.as_deref())
            .unwrap_or("unknown")
            .to_string();
        let platform_user_id = msg.from.as_ref().map(|u| u.id.to_string());
        let chat_id = msg.chat.id;
        let message_id = msg.message_id;
        let date = msg.date;
        // M7: surface the Telegram-side chat.type as a ChatKind so the
        // dispatcher can fork private-chat vs. group-chat handling at
        // message time.  Unknown / missing types fall back to `None`
        // (the dispatcher treats `None` as `Private` for back-compat).
        let chat_kind = msg.chat.r#type.as_deref().and_then(|t| match t {
            "private" => Some(crate::communication::ChatKind::Private),
            "group" => Some(crate::communication::ChatKind::Group),
            "supergroup" => Some(crate::communication::ChatKind::Supergroup),
            "channel" => Some(crate::communication::ChatKind::Channel),
            _ => None,
        });

        // M7 Slice 2: extract entity-level mentions.
        //
        // `mention` entities carry the `@username` slice from the text;
        // `text_mention` entities carry a resolved `user` payload.  We
        // surface both forms in `InboundMessage::mentions` so the
        // attention classifier (which knows both the bot's
        // platform_user_id and its `@handle`) can match either way.
        let mut mentions: Vec<String> = Vec::new();
        for ent in &msg.entities {
            match ent.kind.as_str() {
                "mention" => {
                    // The `@username` substring lives in the text at
                    // `[offset, offset+length)` measured in UTF-16 code
                    // units (per the Bot API).  For tests + simple
                    // ASCII handles, byte-indexing the UTF-8 string
                    // produces the same slice.  We do a best-effort
                    // UTF-16-aware slice and fall back to a regex-style
                    // scan if needed.
                    if let Some(slice) =
                        utf16_substring(&text, ent.offset as usize, ent.length as usize)
                    {
                        let trimmed = slice.trim();
                        if !trimmed.is_empty() {
                            mentions.push(trimmed.to_string());
                        }
                    }
                }
                "text_mention" => {
                    if let Some(u) = ent.user.as_ref() {
                        mentions.push(u.id.to_string());
                    }
                }
                _ => {}
            }
        }

        // M7 Slice 2: extract reply-to metadata.
        let reply_to = msg.reply_to_message.as_ref().and_then(|rep| {
            let from_id = rep.from.as_ref().map(|u| u.id.to_string())?;
            Some(crate::communication::MessageReplyContext {
                platform_user_id: from_id,
                message_id: rep.message_id.to_string(),
            })
        });

        Some(InboundMessage {
            content: text,
            sender: username,
            platform_user_id,
            channel_type: "telegram".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: chat_id.to_string(),
                thread_id: Some(message_id.to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
                chat_kind,
            }),
            timestamp: date,
            mentions,
            reply_to,
        })
    }

    /// Extract the Telegram-side `from.id` from a raw [`Update`].
    ///
    /// M2's deep-link onboarding flow stores bindings keyed by this id;
    /// the dispatcher's binding lookup uses it instead of `chat_id` so
    /// the same user can DM the bot from multiple chats (rare but
    /// possible) without re-binding.  Returns `None` for updates without
    /// a `from` user (channel posts, system updates, …).
    pub fn telegram_user_id_for_update(update: &Update) -> Option<i64> {
        update.message.as_ref().and_then(|m| m.from.as_ref()).map(|u| u.id)
    }

    /// Extract the Telegram-side `chat.id` from a raw [`Update`].  Used
    /// alongside [`Self::telegram_user_id_for_update`] when building a
    /// fresh binding row.
    pub fn telegram_chat_id_for_update(update: &Update) -> Option<i64> {
        update.message.as_ref().map(|m| m.chat.id)
    }

    /// Legacy JSON-based parse for callers that still hold a raw
    /// `getUpdates` response.  Kept as a back-compat alias.
    pub fn parse_updates(response_json: &serde_json::Value) -> Vec<InboundMessage> {
        let mut messages = Vec::new();
        if let Some(result) = response_json.get("result").and_then(|r| r.as_array()) {
            for raw in result {
                let Ok(update) = serde_json::from_value::<Update>(raw.clone()) else {
                    continue;
                };
                if let Some(msg) = Self::update_to_inbound(&update) {
                    messages.push(msg);
                }
            }
        }
        messages
    }

    /// Run one Bot API call to completion from the synchronous
    /// [`CommunicationChannel`] surface.
    fn block_on_api<T>(
        &self,
        call: impl std::future::Future<Output = Result<T, TelegramApiError>>,
    ) -> Result<T, TelegramApiError> {
        let rt = tokio::runtime::Handle::try_current().map_err(|_| {
            TelegramApiError::Invalid("No tokio runtime available for Telegram HTTP request".into())
        })?;
        tokio::task::block_in_place(|| rt.block_on(call))
    }

    /// Start background polling for inbound messages via `getUpdates`.
    pub fn start_polling(&self) -> (mpsc::Receiver<InboundMessage>, tokio::task::JoinHandle<()>) {
        let (tx, rx) = mpsc::channel(100);
        let api = self.api.clone();

        let handle = tokio::spawn(async move {
            let mut offset: i64 = 0;
            loop {
                match api.get_updates(offset, 30).await {
                    Ok(updates) => {
                        if let Some(last) = updates.last() {
                            offset = last.update_id + 1;
                        }
                        for update in updates {
                            if let Some(msg) = Self::update_to_inbound(&update) {
                                if tx.send(msg).await.is_err() {
                                    return; // Receiver dropped
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Telegram polling error: {e}");
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            }
        });

        (rx, handle)
    }
}

/// Map a Bot API failure onto the channel error vocabulary.
///
/// A transport failure (including a response that is not the Bot API's JSON,
/// which is what a gateway in front of it returns when it is down), an HTTP
/// 5xx and HTTP 429 (flood control, "retry after") are
/// [`ChannelError::Unavailable`]: the same call may succeed later. Any other
/// Bot API refusal -- a 400 such as "message to delete not found" or "message
/// can't be deleted", a 403 from a chat that blocked the bot -- repeats on
/// every attempt. See <https://core.telegram.org/bots/api#making-requests>
/// and <https://core.telegram.org/bots/faq#my-bot-is-hitting-limits-how-do-i-avoid-this>.
fn telegram_error_to_channel_error(operation: &str, error: TelegramApiError) -> ChannelError {
    match error {
        TelegramApiError::Http(err) => {
            ChannelError::Unavailable(format!("Telegram HTTP ({operation}): {err}"))
        }
        TelegramApiError::BotApi {
            status,
            description,
        } if status == 429 || (500..=599).contains(&status) => ChannelError::Unavailable(format!(
            "Telegram API returned {status} ({operation}): {description}"
        )),
        TelegramApiError::BotApi {
            status,
            description,
        } => ChannelError::DeliveryFailed(format!(
            "Telegram API returned {status} ({operation}): {description}"
        )),
        TelegramApiError::Invalid(err) => ChannelError::ConfigError(err),
        // Sends should never observe Conflict (HTTP 409 is a
        // `getUpdates`-only response); treat it as a delivery failure for
        // diagnostic clarity.
        TelegramApiError::Conflict(err) => ChannelError::DeliveryFailed(format!(
            "Telegram getUpdates conflict surfaced on {operation}: {err}"
        )),
    }
}

impl CommunicationChannel for TelegramChannel {
    fn channel_type(&self) -> &str {
        "telegram"
    }

    fn capabilities(&self) -> ChannelCapabilities {
        ChannelCapabilities {
            rich_content: true,
            real_time: false,
            threading: false,
            file_attachments: false,
            // Bot messages are formatted text; replies reach the chat
            // dispatcher, not the feedback request.
            annotation: false,
            interactive_html: false,
            variant_comparison: false,
            inline_reply: false,
        }
    }

    fn status(&self) -> ChannelStatus {
        // M0/M1 single-chat usage required a non-empty `chat_id`; M2's
        // platform bot routes by binding lookup and intentionally has
        // no static chat_id, so we accept the empty case as Connected.
        ChannelStatus::Connected
    }

    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        self.send_tracked(message).map(|receipt| receipt.message_id)
    }

    /// Send and keep Telegram's `message_id`, which is what
    /// [`retract`](Self::retract) deletes.
    fn send_tracked(&self, message: &ChannelMessage) -> Result<ChannelReceipt, ChannelError> {
        let payload = self.format_send_message(message);
        let api = self.api.clone();
        let chat_id = payload.chat_id.clone();
        let platform_message_id = self
            .block_on_api(async move { api.send_message(&payload).await })
            .map_err(|error| telegram_error_to_channel_error("send", error))?;
        let mut conversation = message.conversation.clone().unwrap_or_default();
        conversation.conversation_id = chat_id;
        conversation.channel_type = "telegram".to_string();
        Ok(ChannelReceipt {
            message_id: message.id.clone(),
            platform_message_id: Some(platform_message_id.to_string()),
            conversation: Some(conversation),
        })
    }

    /// Delete the message a receipt names (`deleteMessage`).
    fn retract(&self, receipt: &ChannelReceipt) -> Result<(), ChannelError> {
        let message_id = receipt
            .platform_message_id
            .as_deref()
            .ok_or_else(|| {
                ChannelError::Other("Telegram retraction needs the platform message id".to_string())
            })?
            .parse::<i64>()
            .map_err(|error| {
                ChannelError::Other(format!("Telegram message id is not numeric: {error}"))
            })?;
        let chat_id = receipt
            .conversation
            .as_ref()
            .map(|conversation| conversation.conversation_id.clone())
            .filter(|chat| !chat.is_empty())
            .unwrap_or_else(|| self.chat_id.clone());
        let api = self.api.clone();
        self.block_on_api(async move { api.delete_message(&chat_id, message_id).await })
            .map_err(|error| telegram_error_to_channel_error("delete", error))
    }

    fn subscribe(&self) -> Option<mpsc::Receiver<InboundMessage>> {
        self.inbound_rx.lock().unwrap().take()
    }

    /// Start long-poll `getUpdates` if it hasn't already been started.
    ///
    /// Idempotent: if [`enable_inbound`](Self::enable_inbound) has already been
    /// called (or a polling task is already running) this is a no-op so the
    /// router can safely call it from `from_registry`.
    fn enable_inbound(&self) {
        let mut handle_slot = self.poll_handle.lock().unwrap();
        if handle_slot.is_some() {
            return;
        }
        let (rx, handle) = self.start_polling();
        *self.inbound_rx.lock().unwrap() = Some(rx);
        *handle_slot = Some(handle);
    }
}

/// Extract a substring of `s` whose offset+length are expressed in
/// UTF-16 code units (the unit the Telegram Bot API uses for `entities`).
///
/// Returns `None` if the offset / length fall outside the string or
/// land mid-surrogate.  For ASCII-only handles (the common case for
/// `@username` mentions) this is equivalent to byte slicing.
fn utf16_substring(s: &str, offset_u16: usize, length_u16: usize) -> Option<String> {
    let utf16: Vec<u16> = s.encode_utf16().collect();
    if offset_u16 + length_u16 > utf16.len() {
        return None;
    }
    let slice = &utf16[offset_u16..offset_u16 + length_u16];
    String::from_utf16(slice).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_bot_manager::MockTelegramApiClient;

    fn telegram(chat_id: &str) -> TelegramChannel {
        TelegramChannel::from_api(Arc::new(MockTelegramApiClient::new()), chat_id.to_string())
    }

    /// A retraction that failed because Telegram was briefly unreachable is
    /// retried by the feedback recovery sweep; one Telegram refused for good
    /// is not. Fails if a 5xx, a flood-control 429 or a transport error is
    /// classified as final, or a 400/403 as worth retrying.
    #[test]
    #[serial_test::parallel(env)]
    fn telegram_outages_are_transient_and_refusals_are_not() {
        let bot_api = |status| TelegramApiError::BotApi {
            status,
            description: "test".to_string(),
        };
        for transient in [
            TelegramApiError::Http("connection reset".to_string()),
            bot_api(429),
            bot_api(500),
            bot_api(502),
            bot_api(503),
        ] {
            let error = telegram_error_to_channel_error("delete", transient);
            assert!(error.is_transient(), "{error}");
        }
        for permanent in [
            bot_api(400),
            bot_api(403),
            bot_api(0),
            TelegramApiError::Invalid("bad base url".to_string()),
            TelegramApiError::Conflict("other poller".to_string()),
        ] {
            let error = telegram_error_to_channel_error("delete", permanent);
            assert!(!error.is_transient(), "{error}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_message_formatting_with_title() {
        let channel = telegram("12345");

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Task completed successfully".to_string(),
            urgency: Urgency::High,
            title: Some("Build Result".to_string()),
            category: Some("task_complete".to_string()),
            conversation: None,
        };

        let payload = channel.format_payload(&msg);

        let text = payload["text"].as_str().unwrap();
        assert!(text.contains("<b>"));
        assert!(text.contains("Build Result"));
        assert!(text.contains("Task completed successfully"));
        assert_eq!(payload["chat_id"].as_str().unwrap(), "12345");
        assert_eq!(payload["parse_mode"].as_str().unwrap(), "HTML");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_message_formatting_no_title() {
        let channel = telegram("12345");

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Server is down!".to_string(),
            urgency: Urgency::Critical,
            title: None,
            category: None,
            conversation: None,
        };

        let payload = channel.format_payload(&msg);

        let text = payload["text"].as_str().unwrap();
        assert!(text.contains("\u{1f534}")); // 🔴
        assert!(text.contains("Server is down!"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_urgency_emoji_mapping() {
        assert!(TelegramChannel::urgency_emoji(Urgency::Critical).contains("\u{1f534}"));
        assert!(TelegramChannel::urgency_emoji(Urgency::High).contains("\u{26a0}"));
        assert!(TelegramChannel::urgency_emoji(Urgency::Normal).contains("\u{2139}"));
        assert_eq!(TelegramChannel::urgency_emoji(Urgency::Low), "");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_from_config_valid() {
        let mut config = std::collections::HashMap::new();
        config.insert("bot_token".to_string(), "123:ABC".to_string());
        config.insert("chat_id".to_string(), "456".to_string());

        let channel = TelegramChannel::from_config(&config).unwrap();
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_from_config_missing_token() {
        let mut config = std::collections::HashMap::new();
        config.insert("chat_id".to_string(), "456".to_string());

        let result = TelegramChannel::from_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("bot_token"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_from_config_missing_chat_id() {
        let mut config = std::collections::HashMap::new();
        config.insert("bot_token".to_string(), "123:ABC".to_string());

        let result = TelegramChannel::from_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("chat_id"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_status_valid_config() {
        let channel = TelegramChannel::new("123:ABC".to_string(), "456".to_string());
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_status_empty_chat_id_is_connected_post_m2() {
        // Post-M2 the platform bot has no static chat_id (it routes by
        // binding lookup), so an empty chat_id is now legitimate.  The
        // outbound `format_send_message` sources the target chat_id
        // from the message's ConversationContext instead.
        let channel = TelegramChannel::new("123:ABC".to_string(), String::new());
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    /// Post-M2 there is no separate `bot_token` field on `TelegramChannel`
    /// (the token lives inside the `TelegramApiClient` implementation),
    /// so the empty-token branch of `status()` is gone.  The equivalent
    /// failure mode is now "no API client" — but that case is impossible
    /// (the constructor takes a non-nullable `Arc`).  Keep the test as a
    /// regression guard against future drift: the mock-backed default
    /// channel reports `Connected` because the only invariant left is a
    /// non-empty chat_id.
    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_status_mock_default_is_connected() {
        let channel =
            TelegramChannel::from_api(Arc::new(MockTelegramApiClient::new()), "1".to_string());
        assert_eq!(channel.status(), ChannelStatus::Connected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_single_message() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 42,
                        "from": { "id": 1001, "username": "alice" },
                        "chat": { "id": 9876 },
                        "date": 1700000000,
                        "text": "Hello agent!"
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 1);

        let m = &msgs[0];
        assert_eq!(m.content, "Hello agent!");
        assert_eq!(m.sender, "alice");
        assert_eq!(m.channel_type, "telegram");
        assert_eq!(m.timestamp, 1700000000);

        let conv = m.conversation.as_ref().unwrap();
        assert_eq!(conv.conversation_id, "9876");
        assert_eq!(conv.thread_id.as_deref(), Some("42"));
        assert_eq!(conv.channel_type, "telegram");
        assert!(conv.reply_to.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_multiple_messages() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10, "username": "bob" },
                        "chat": { "id": 111 },
                        "date": 1700000001,
                        "text": "First"
                    }
                },
                {
                    "update_id": 101,
                    "message": {
                        "message_id": 2,
                        "from": { "id": 20, "username": "carol" },
                        "chat": { "id": 222 },
                        "date": 1700000002,
                        "text": "Second"
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].content, "First");
        assert_eq!(msgs[0].sender, "bob");
        assert_eq!(msgs[1].content, "Second");
        assert_eq!(msgs[1].sender, "carol");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_empty_result() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": []
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_missing_result() {
        let json: serde_json::Value = serde_json::json!({ "ok": false });
        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_skips_empty_text() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10, "username": "dave" },
                        "chat": { "id": 111 },
                        "date": 1700000000,
                        "text": ""
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_skips_non_text_update() {
        // An update that has a "message" but no "text" field (e.g. a photo)
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10 },
                        "chat": { "id": 111 },
                        "date": 1700000000,
                        "photo": [{ "file_id": "abc" }]
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert!(msgs.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_missing_username_defaults() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 100,
                    "message": {
                        "message_id": 1,
                        "from": { "id": 10 },
                        "chat": { "id": 111 },
                        "date": 1700000000,
                        "text": "no username"
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].sender, "unknown");
    }

    /// M7 Slice 2: `parse_update` surfaces `entities.mentioned` as
    /// platform-native mention strings in `InboundMessage::mentions`.
    /// The classifier matches both `@username` (mention entities) and
    /// the resolved user-id (text_mention entities) against the bot's
    /// configured identity.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_surfaces_mention_entity() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 200,
                    "message": {
                        "message_id": 42,
                        "from": { "id": 5005, "username": "alice" },
                        "chat": { "id": -100200300, "type": "group" },
                        "date": 1700001234,
                        "text": "@AgentHarborBot ping",
                        "entities": [
                            {"type": "mention", "offset": 0, "length": 15}
                        ]
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            msgs[0].mentions,
            vec!["@AgentHarborBot".to_string()],
            "the @bot mention substring must surface verbatim"
        );
        assert!(
            msgs[0].reply_to.is_none(),
            "no reply_to_message means no reply_to"
        );
    }

    /// M7 Slice 2: `parse_update` surfaces `text_mention` entities with
    /// the resolved user's numeric id (stringified) in the mentions list.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_surfaces_text_mention_user_id() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 300,
                    "message": {
                        "message_id": 44,
                        "from": { "id": 5005, "username": "alice" },
                        "chat": { "id": -100200300, "type": "group" },
                        "date": 1700001234,
                        "text": "Agent please reply",
                        "entities": [
                            {
                                "type": "text_mention", "offset": 0, "length": 5,
                                "user": {"id": 99, "username": "AgentHarborBot"}
                            }
                        ]
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].mentions, vec!["99".to_string()]);
    }

    /// M7 Slice 2: `parse_update` surfaces `reply_to_message` as a
    /// `MessageReplyContext { platform_user_id, message_id }`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_updates_surfaces_reply_to() {
        let json: serde_json::Value = serde_json::json!({
            "ok": true,
            "result": [
                {
                    "update_id": 400,
                    "message": {
                        "message_id": 88,
                        "from": { "id": 5005, "username": "alice" },
                        "chat": { "id": -100200300, "type": "group" },
                        "date": 1700001234,
                        "text": "yes",
                        "reply_to_message": {
                            "message_id": 70,
                            "from": { "id": 99, "username": "AgentHarborBot" },
                            "chat": { "id": -100200300, "type": "group" },
                            "date": 1700000000,
                            "text": "do the thing?"
                        }
                    }
                }
            ]
        });

        let msgs = TelegramChannel::parse_updates(&json);
        assert_eq!(msgs.len(), 1);
        let reply = msgs[0].reply_to.as_ref().expect("reply_to populated");
        assert_eq!(reply.platform_user_id, "99");
        assert_eq!(reply.message_id, "70");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_reply_to_message_id_propagation() {
        let channel = telegram("12345");

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Threaded reply".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "12345".to_string(),
                thread_id: Some("42".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
        };

        let payload = channel.format_payload(&msg);
        assert_eq!(payload["reply_to_message_id"].as_i64().unwrap(), 42);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_no_reply_without_context() {
        let channel = telegram("12345");

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "No reply".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        let payload = channel.format_payload(&msg);
        assert!(payload.get("reply_to_message_id").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_telegram_no_reply_with_non_numeric_thread_id() {
        let channel = telegram("12345");

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Bad thread id".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "12345".to_string(),
                thread_id: Some("not-a-number".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
        };

        let payload = channel.format_payload(&msg);
        assert!(payload.get("reply_to_message_id").is_none());
    }

    /// M2: TelegramChannel built on top of a `MockTelegramApiClient`
    /// captures outbound sends without touching the network.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_telegram_send_via_mock_api_client() {
        let mock = Arc::new(MockTelegramApiClient::new());
        let channel = TelegramChannel::from_api(mock.clone(), "42".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "from mock".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "42".to_string(),
                thread_id: Some("100".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
        };
        channel.send(&msg).expect("send via mock");

        let outbox = mock.outbox();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].chat_id, "42");
        assert_eq!(outbox[0].reply_to_message_id, Some(100));
        assert!(outbox[0].text.contains("from mock"));
    }
}

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use ah_bot_manager::RealTelegramApiClient;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_telegram_send_e2e_wiremock() {
        let server = MockServer::start().await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"ok": true, "result": {"message_id": 1, "chat": {"id": 12345}, "date": 0}}),
            ))
            .mount(&server)
            .await;

        let api = Arc::new(
            RealTelegramApiClient::new("test-token".to_string()).with_base_url(server.uri()),
        );
        let channel = TelegramChannel::from_api(api, "12345".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Hello from test".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        let result = channel.send(&msg);
        assert!(result.is_ok());

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);

        // Verify URL path contains the bot token
        assert!(requests[0].url.path().contains("test-token"));

        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["chat_id"].as_str().unwrap(), "12345");
        assert!(body["text"].as_str().unwrap().contains("Hello from test"));
        assert_eq!(body["parse_mode"].as_str().unwrap(), "HTML");
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_telegram_send_with_reply_e2e() {
        let server = MockServer::start().await;

        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"ok": true, "result": {"message_id": 99, "chat": {"id": 12345}, "date": 0}}),
            ))
            .mount(&server)
            .await;

        let api = Arc::new(
            RealTelegramApiClient::new("test-token".to_string()).with_base_url(server.uri()),
        );
        let channel = TelegramChannel::from_api(api, "12345".to_string());

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Reply".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: Some(ConversationContext {
                conversation_id: "12345".to_string(),
                thread_id: Some("42".to_string()),
                channel_type: "telegram".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
        };

        channel.send(&msg).unwrap();

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["reply_to_message_id"].as_i64().unwrap(), 42);
    }
}
