// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Communication channel abstraction for Agent Harbor.
//!
//! Defines the `CommunicationChannel` trait and supporting types.
//! See `specs/Communication-Channels.md`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use tracing::{info, warn};
use uuid::Uuid;

/// Message urgency levels for routing decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Urgency {
    /// Informational only (task progress, status updates)
    Low,
    /// Actionable but not time-sensitive (review requests, suggestions)
    Normal,
    /// Needs attention soon (errors, blocking issues)
    High,
    /// Immediate attention required (security alerts, critical failures)
    Critical,
}

/// Capabilities declared by a communication channel.
///
/// Every field defaults to `false`: a channel that does not state a
/// capability does not have it. In particular [`annotation`](Self::annotation)
/// is never inferred from [`rich_content`](Self::rich_content) — Slack, email
/// and Telegram all render rich content and none of them lets a user draw on a
/// design — because whether an annotated request is deliverable on a channel
/// is exactly the question this field answers
/// (`specs/Communication-Channels.md` § "Channel Capabilities").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCapabilities {
    /// Supports rich content (markdown, images, code blocks)
    pub rich_content: bool,
    /// Supports real-time bidirectional communication
    pub real_time: bool,
    /// Supports threaded conversations
    pub threading: bool,
    /// Supports file attachments
    pub file_attachments: bool,
    /// Lets the user draw on an attachment and anchor comments to a location
    /// on it (`specs/Agent-Feedback.md` § "Annotations").
    #[serde(default)]
    pub annotation: bool,
    /// Hosts agent-authored interactive HTML (the sandboxed iframe of
    /// `specs/Agent-Feedback.md` § "Iframe rendering").
    #[serde(default)]
    pub interactive_html: bool,
    /// Shows several candidate designs side by side, each annotatable on its
    /// own, with one expressed preference.
    #[serde(default)]
    pub variant_comparison: bool,
    /// Lets the user answer a feedback request where it appears.
    #[serde(default)]
    pub inline_reply: bool,
}

impl ChannelCapabilities {
    /// A channel with every capability: the full feedback surface.
    pub const fn full() -> Self {
        Self {
            rich_content: true,
            real_time: true,
            threading: true,
            file_attachments: true,
            annotation: true,
            interactive_html: true,
            variant_comparison: true,
            inline_reply: true,
        }
    }

    /// Whether the channel has `capability`.
    pub fn supports(&self, capability: ChannelCapability) -> bool {
        match capability {
            ChannelCapability::RichContent => self.rich_content,
            ChannelCapability::Attachments => self.file_attachments,
            ChannelCapability::Annotation => self.annotation,
            ChannelCapability::InteractiveHtml => self.interactive_html,
            ChannelCapability::VariantComparison => self.variant_comparison,
            ChannelCapability::InlineReply => self.inline_reply,
        }
    }

    /// The capabilities in `needs` this channel lacks, in canonical order.
    ///
    /// Empty means the channel can serve a request with those needs in full;
    /// anything else means the request must be announced on the channel with
    /// a link to a surface that can serve it, never flattened to fit.
    pub fn unmet(&self, needs: &[ChannelCapability]) -> Vec<ChannelCapability> {
        let mut unmet: Vec<ChannelCapability> =
            needs.iter().copied().filter(|need| !self.supports(*need)).collect();
        unmet.sort();
        unmet.dedup();
        unmet
    }

    /// Whether this channel serves a request with `needs` in full.
    pub fn serves(&self, needs: &[ChannelCapability]) -> bool {
        self.unmet(needs).is_empty()
    }
}

pub use ah_rest_api_contract::channels::{ChannelCapability, builtin_channel};

/// Capabilities of Agent Harbor's own surfaces.
///
/// These are the capabilities the surfaces actually have today:
///
/// - **CLI** — Markdown in the terminal and interactive prompts; no inline
///   media, no drawing, no HTML.
/// - **WebUI** — the full feedback renderer: attachments, annotation over
///   images and rendered HTML, `custom_form` iframes, variant comparison.
/// - **REST API** — the structured request itself, with content links and the
///   `respond` endpoint; whatever the client renders, nothing is lost on the
///   way to it.
/// - **Launcher** — the keyboard-shortcut prompt box
///   (`specs/Slint-Tier1-Launcher-PRD.md`). It is local, interactive and
///   graphical, and a request returning to it is served by the Agent Harbor
///   app's feedback surface (the same renderer as the WebUI), so it has every
///   capability. The expected dominant entry point is also the most capable
///   one, and the model says so rather than averaging it away.
/// - **Tray** — the tray icon's menu: a short text line and a link. It cannot
///   show media, host HTML, let the user draw or take an answer, so every
///   request delivered to it is an announcement linking to the app.
pub const fn builtin_channel_capabilities(channel: &str) -> Option<ChannelCapabilities> {
    // `match` on `&str` is not const-stable; compare bytes instead.
    const fn eq(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    if eq(channel, builtin_channel::CLI) {
        Some(ChannelCapabilities {
            rich_content: true,
            real_time: true,
            threading: false,
            file_attachments: false,
            annotation: false,
            interactive_html: false,
            variant_comparison: false,
            inline_reply: true,
        })
    } else if eq(channel, builtin_channel::WEBUI) {
        Some(ChannelCapabilities {
            threading: false,
            ..ChannelCapabilities::full()
        })
    } else if eq(channel, builtin_channel::REST_API) {
        Some(ChannelCapabilities::full())
    } else if eq(channel, builtin_channel::LAUNCHER) {
        Some(ChannelCapabilities {
            threading: false,
            ..ChannelCapabilities::full()
        })
    } else if eq(channel, builtin_channel::TRAY) {
        Some(ChannelCapabilities {
            rich_content: false,
            real_time: true,
            threading: false,
            file_attachments: false,
            annotation: false,
            interactive_html: false,
            variant_comparison: false,
            inline_reply: false,
        })
    } else {
        None
    }
}

/// The built-in channel set: Agent Harbor's own surfaces with their
/// capabilities, in a stable order.
pub fn builtin_channels() -> Vec<(&'static str, ChannelCapabilities)> {
    [
        builtin_channel::CLI,
        builtin_channel::WEBUI,
        builtin_channel::REST_API,
        builtin_channel::LAUNCHER,
        builtin_channel::TRAY,
    ]
    .into_iter()
    .map(|channel| {
        let capabilities = builtin_channel_capabilities(channel)
            .expect("every built-in channel has declared capabilities");
        (channel, capabilities)
    })
    .collect()
}

/// What a channel reports about one delivered message, so the message can be
/// retracted later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelReceipt {
    /// The Agent Harbor message id the delivery was sent under.
    pub message_id: MessageId,
    /// The platform's own id for the message (Telegram `message_id`, Slack
    /// `ts`, ...), when the transport reports one.
    pub platform_message_id: Option<String>,
    /// The conversation the message was posted in.
    pub conversation: Option<ConversationContext>,
}

/// Unique message identifier for delivery tracking.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageId(pub String);

impl MessageId {
    pub fn new() -> Self {
        Self(Uuid::new_v4().to_string())
    }
}

impl Default for MessageId {
    fn default() -> Self {
        Self::new()
    }
}

/// Platform-side chat-type discriminator surfaced on
/// [`ConversationContext`] so the dispatcher can branch private-chat vs.
/// group-chat handling at message time.
///
/// M7 (Telegram-Chat initiative) — Slice 1: the dispatcher routes
/// `Private` inbound through the existing M2 per-user binding lookup
/// and `Group`/`Supergroup`/`Channel` inbound through the new
/// `chat_room_bindings` lookup.  Other networks (Slack, Discord, …) map
/// their own room-type taxonomy onto this enum when their
/// `ConversationalChannel` impl lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatKind {
    /// One-to-one chat between the user and the bot.  Maps to
    /// Telegram's `private`, Slack's IM, Discord DM, Teams personal
    /// chat, Zulip private message.
    Private,
    /// Small group (Telegram `group`); Slack/Discord/Teams channels
    /// without supergroup semantics map here too.
    Group,
    /// Large group (Telegram `supergroup`).  Distinguished from
    /// [`ChatKind::Group`] only because Telegram does — the dispatcher
    /// treats both the same.
    Supergroup,
    /// Broadcast channel (Telegram `channel`).  Currently treated the
    /// same as a group by the dispatcher; future Slice-2 work may
    /// distinguish them for the attention model.
    Channel,
}

impl ChatKind {
    /// True when the chat is one of the group-style rooms (Group,
    /// Supergroup, Channel).  Used by the dispatcher to decide between
    /// the user-binding and room-binding lookup paths.
    pub fn is_group(self) -> bool {
        matches!(
            self,
            ChatKind::Group | ChatKind::Supergroup | ChatKind::Channel
        )
    }
}

/// Conversation context for threading messages.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationContext {
    /// Unique conversation identifier.
    pub conversation_id: String,
    /// Platform-specific thread ID (Slack thread_ts, Telegram message_id, etc.)
    pub thread_id: Option<String>,
    /// Channel this conversation belongs to.
    pub channel_type: String,
    /// Message this is a reply to (if any).
    pub reply_to: Option<MessageId>,
    /// M7: platform-side chat type, when the transport surfaces one
    /// (Telegram `chat.type`, Slack `channel.is_im`/`is_private`, …).
    /// `None` for transports without a chat-kind concept; the
    /// dispatcher treats `None` as [`ChatKind::Private`] for backwards
    /// compatibility with the M2 single-user path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_kind: Option<ChatKind>,
}

/// Reference to a message that was directly replied to.
///
/// Populated by transports that surface a reply-to relationship at the
/// message level (Telegram `reply_to_message`, Slack `thread_ts`, …).
/// M7 (Slice 2): used by the group attention model to detect "reply to
/// bot" as an Invoke trigger.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageReplyContext {
    /// Platform-side user id of the user whose message was replied to.
    pub platform_user_id: String,
    /// Platform-side message id of the replied-to message.
    pub message_id: String,
}

/// An inbound message received from a user through a channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundMessage {
    /// Message content.
    pub content: String,
    /// Display-friendly sender identifier (e.g. Slack username, Telegram
    /// username).  Used in logs and CLI output but **not** as the
    /// dispatcher's authorization key.
    pub sender: String,
    /// Stable platform-specific user id, when the transport surfaces one
    /// (Telegram `from.id`, Slack `user`, …).  M2 deep-link onboarding
    /// uses this as the key for `telegram_user_bindings` lookups so the
    /// same user binding survives username changes and DM-channel
    /// recreation.  `None` when the transport does not expose a stable
    /// id (e.g. plain SMTP).
    #[serde(default)]
    pub platform_user_id: Option<String>,
    /// Which channel this came from.
    pub channel_type: String,
    /// Conversation context for threading.
    pub conversation: Option<ConversationContext>,
    /// When the message was received (Unix timestamp).
    pub timestamp: u64,
    /// M7 (Slice 2): native mention list surfaced by the transport.
    ///
    /// For Telegram: a mix of `@username` strings (from `entities.mention`)
    /// and numeric Telegram user ids stringified (from
    /// `entities.text_mention`).  The dispatcher's
    /// `AttentionClassifier` matches BOTH the bot's `platform_user_id`
    /// AND its `@bot_handle` against this list, so callers do not need
    /// to resolve `@username` → numeric id up-front.
    ///
    /// Empty when no mentions are present or when the transport does
    /// not surface entity-level mention metadata (e.g. plain SMTP).
    #[serde(default)]
    pub mentions: Vec<String>,
    /// M7 (Slice 2): when the message is a direct reply, the original
    /// message's sender platform_user_id + message id.  `None` for
    /// non-reply messages.
    #[serde(default)]
    pub reply_to: Option<MessageReplyContext>,
}

/// Agent status events reported through channels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentStatusEvent {
    /// Agent is actively working on a task.
    Working { task_id: String, detail: String },
    /// Agent is waiting (for human feedback, external resource, etc.)
    Waiting { task_id: String, reason: String },
    /// Agent completed a task.
    Completed { task_id: String, summary: String },
    /// Agent encountered a failure.
    Failed { task_id: String, error: String },
    /// Periodic heartbeat check-in.
    Heartbeat { status: String },
}

/// Structured error type for channel operations.
#[derive(Debug, Clone, thiserror::Error, Serialize, Deserialize)]
pub enum ChannelError {
    #[error("Channel not connected: {0}")]
    NotConnected(String),
    #[error("Delivery failed: {0}")]
    DeliveryFailed(String),
    #[error("Configuration error: {0}")]
    ConfigError(String),
    #[error("Channel error: {0}")]
    Other(String),
    /// The channel cannot perform the operation at all (for example, an
    /// incoming webhook cannot delete a message it posted).
    #[error("Unsupported by channel: {0}")]
    Unsupported(String),
    /// The channel could not be reached, or answered with a failure it
    /// documents as temporary (a network error, an HTTP 5xx, a rate limit, an
    /// SMTP 4xx reply). The same operation may succeed if it is tried again
    /// later; every other variant is expected to fail the same way again.
    #[error("Channel temporarily unavailable: {0}")]
    Unavailable(String),
}

impl ChannelError {
    /// Whether a later attempt at the same operation may succeed
    /// ([`ChannelError::Unavailable`]). A caller that retries -- the recovery
    /// sweep retrying a feedback retraction -- retries only these, and
    /// records every other error as final.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }
}

/// A message to be sent through a communication channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMessage {
    /// Unique message identifier for delivery tracking.
    pub id: MessageId,
    /// Message content (plain text or markdown depending on channel capabilities)
    pub content: String,
    /// Message urgency for routing
    pub urgency: Urgency,
    /// Optional title/subject
    pub title: Option<String>,
    /// Optional category for filtering (e.g., "task_complete", "error", "feedback_request")
    pub category: Option<String>,
    /// Conversation context for threading.
    pub conversation: Option<ConversationContext>,
}

/// Status of a communication channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelStatus {
    /// Channel is connected and ready
    Connected,
    /// Channel is configured but not currently connected
    Disconnected,
    /// Channel configuration is invalid
    Error(String),
}

impl fmt::Display for ChannelStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connected => write!(f, "connected"),
            Self::Disconnected => write!(f, "disconnected"),
            Self::Error(e) => write!(f, "error: {e}"),
        }
    }
}

/// Abstract communication channel interface.
///
/// Each channel implementation handles a specific transport (CLI, Slack, email, etc.).
/// The Manager Agent and ChannelRouter use this trait to send messages without
/// knowing the transport details.
pub trait CommunicationChannel: Send + Sync {
    /// Channel type identifier (e.g., "cli", "slack", "email")
    fn channel_type(&self) -> &str;

    /// Declared capabilities of this channel.
    fn capabilities(&self) -> ChannelCapabilities;

    /// Current connection status.
    fn status(&self) -> ChannelStatus;

    /// Send a message through the channel. Returns a message ID for tracking.
    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError>;

    /// Send a message and report what the platform knows about it, so the
    /// message can be retracted later.
    ///
    /// The default delegates to [`send`](Self::send) and reports no platform
    /// id; transports whose platform returns one (Telegram) override it.
    fn send_tracked(&self, message: &ChannelMessage) -> Result<ChannelReceipt, ChannelError> {
        let message_id = self.send(message)?;
        Ok(ChannelReceipt {
            message_id,
            platform_message_id: None,
            conversation: message.conversation.clone(),
        })
    }

    /// Whether [`send_tracked`](Self::send_tracked) delivers a message at
    /// most once per [`ChannelMessage::id`], so that sending it again after
    /// an interrupted attempt whose outcome is unknown cannot post it twice.
    ///
    /// The default is `false`, and no built-in transport overrides it:
    /// Telegram's `sendMessage`, Slack's `chat.postMessage`, incoming webhooks
    /// and SMTP take no idempotency key. A caller that cannot tell whether an
    /// interrupted send reached the platform must therefore choose between
    /// at-most-once and at-least-once itself
    /// (`specs/Communication-Channels.md` § "Delivery survives a restart").
    fn idempotent_sends(&self) -> bool {
        false
    }

    /// Remove a previously delivered message from the channel.
    ///
    /// The default is [`ChannelError::Unsupported`]: a transport that cannot
    /// delete (an incoming webhook) must say so, and the caller then posts a
    /// retraction notice instead (`specs/Communication-Channels.md`
    /// § "Withdrawal retracts the delivery").
    fn retract(&self, receipt: &ChannelReceipt) -> Result<(), ChannelError> {
        let _ = receipt;
        Err(ChannelError::Unsupported(format!(
            "channel '{}' cannot delete delivered messages",
            self.channel_type()
        )))
    }

    /// Subscribe to inbound messages. Returns None if the channel doesn't support receiving.
    fn subscribe(&self) -> Option<tokio::sync::mpsc::Receiver<InboundMessage>> {
        None // Default: no inbound support
    }

    /// Start any background work needed to receive inbound messages (e.g. long-polling).
    ///
    /// Default is a no-op for outbound-only channels.  Inbound-capable channels override
    /// this to spawn their polling/listening task and stash the receiver where
    /// [`subscribe`](Self::subscribe) can hand it out.  `ChannelRouter::from_registry`
    /// calls this on every channel after construction.
    fn enable_inbound(&self) {}
}

/// CLI channel -- the built-in default channel using stdout/stderr.
pub struct CliChannel;

impl CommunicationChannel for CliChannel {
    fn channel_type(&self) -> &str {
        builtin_channel::CLI
    }

    fn capabilities(&self) -> ChannelCapabilities {
        // Terminal: ANSI + markdown rendering and interactive prompts.
        builtin_channel_capabilities(builtin_channel::CLI).expect("the CLI is a built-in channel")
    }

    fn status(&self) -> ChannelStatus {
        ChannelStatus::Connected // CLI is always available
    }

    fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        if let Some(ref title) = message.title {
            warn!(urgency = ?message.urgency, "{title}");
        }
        info!("{}", message.content);
        Ok(message.id.clone())
    }
}

/// Declares one of Agent Harbor's own surfaces as a [`CommunicationChannel`].
///
/// The launcher, the tray and the REST API are reached through the server's
/// durable per-channel feedback feed (`GET /api/v1/feedback-deliveries`), which
/// the surface reads; `send` here only records the message in the process log,
/// exactly as [`CliChannel`] does. What these types contribute is the honest
/// capability declaration that decides how a request is delivered to them.
macro_rules! surface_channel {
    ($(#[$doc:meta])* $name:ident, $id:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default)]
        pub struct $name;

        impl CommunicationChannel for $name {
            fn channel_type(&self) -> &str {
                $id
            }

            fn capabilities(&self) -> ChannelCapabilities {
                builtin_channel_capabilities($id).expect("declared built-in channel")
            }

            fn status(&self) -> ChannelStatus {
                ChannelStatus::Connected
            }

            fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
                info!(channel = $id, category = ?message.category, "{}", message.content);
                Ok(message.id.clone())
            }
        }
    };
}

surface_channel!(
    /// The keyboard-shortcut prompt box (`specs/Slint-Tier1-Launcher-PRD.md`),
    /// answered through the Agent Harbor app's feedback surface.
    LauncherChannel,
    builtin_channel::LAUNCHER
);
surface_channel!(
    /// The Agent Harbor app's tray icon: announcements with a link.
    TrayChannel,
    builtin_channel::TRAY
);
surface_channel!(
    /// Programmatic REST API clients, which receive the structured request.
    RestApiChannel,
    builtin_channel::REST_API
);

/// Registry mapping conversations to task sessions.
///
/// Provides an in-memory mapping from `conversation_id` to `task_id` so that
/// inbound messages arriving on an existing conversation thread can be routed
/// to the correct agent session.
pub struct ConversationRegistry {
    /// Maps conversation_id -> task_id.
    conversations: std::sync::Mutex<HashMap<String, String>>,
}

impl ConversationRegistry {
    pub fn new() -> Self {
        Self {
            conversations: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Register a new conversation for a task.
    pub fn register(&self, conversation_id: &str, task_id: &str) {
        self.conversations
            .lock()
            .unwrap()
            .insert(conversation_id.to_string(), task_id.to_string());
    }

    /// Look up which task a conversation belongs to.
    pub fn lookup_task(&self, conversation_id: &str) -> Option<String> {
        self.conversations.lock().unwrap().get(conversation_id).cloned()
    }

    /// Remove a conversation mapping.
    pub fn unregister(&self, conversation_id: &str) -> Option<String> {
        self.conversations.lock().unwrap().remove(conversation_id)
    }

    /// List all active conversations as (conversation_id, task_id) pairs.
    pub fn list(&self) -> Vec<(String, String)> {
        self.conversations
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

impl Default for ConversationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Routes messages to appropriate channels based on urgency and preferences.
pub struct ChannelRouter {
    channels: Vec<Box<dyn CommunicationChannel>>,
    conversations: ConversationRegistry,
}

impl ChannelRouter {
    /// Create a new router with the given channels.
    pub fn new(channels: Vec<Box<dyn CommunicationChannel>>) -> Self {
        Self {
            channels,
            conversations: ConversationRegistry::new(),
        }
    }

    /// Append a channel to the existing router.  Used by the M2 server
    /// startup path to inject a platform-bot `TelegramChannel` that was
    /// not present in the DB-backed registry snapshot.
    pub fn push_channel(&mut self, channel: Box<dyn CommunicationChannel>) {
        channel.enable_inbound();
        self.channels.push(channel);
    }

    /// Whether the router carries any channel of the given type.
    pub fn has_channel_of_type(&self, channel_type: &str) -> bool {
        self.channels.iter().any(|c| c.channel_type() == channel_type)
    }

    /// Create a router from the channel registry, constructing channels from stored config.
    ///
    /// After construction, calls [`CommunicationChannel::enable_inbound`] on every channel
    /// so inbound-capable transports (e.g. Telegram long-poll) start their background
    /// listeners.  Channels that don't support inbound use the trait's default no-op.
    pub fn from_registry(registry: &crate::channel_registry::ChannelRegistry) -> Self {
        let mut channels: Vec<Box<dyn CommunicationChannel>> = vec![Box::new(CliChannel)];

        if let Some(slack_config) = registry.channels.get("slack") {
            if let Ok(slack) = crate::slack_channel::SlackChannel::from_config(&slack_config.config)
            {
                channels.push(Box::new(slack));
            }
        }

        if let Some(telegram_config) = registry.channels.get("telegram") {
            if let Ok(telegram) =
                crate::telegram_channel::TelegramChannel::from_config(&telegram_config.config)
            {
                channels.push(Box::new(telegram));
            }
        }

        if let Some(email_config) = registry.channels.get("email") {
            if let Ok(email) = crate::email_channel::EmailChannel::from_config(&email_config.config)
            {
                channels.push(Box::new(email));
            }
        }

        for channel in &channels {
            channel.enable_inbound();
        }

        Self::new(channels)
    }

    /// Create a router with just the CLI channel.
    pub fn cli_only() -> Self {
        Self::new(vec![Box::new(CliChannel)])
    }

    /// Route a message to a specific channel type, bypassing the
    /// urgency-based fanout in [`route`](Self::route).
    ///
    /// Used by the inbound chat dispatcher: an agent's reply must land
    /// on the same transport the user messaged from, not on whichever
    /// channel happens to be first in the router.
    pub fn route_to_channel(
        &self,
        channel_type: &str,
        message: &ChannelMessage,
    ) -> Result<MessageId, ChannelError> {
        let channel = self
            .channels
            .iter()
            .find(|c| c.channel_type() == channel_type && c.status() == ChannelStatus::Connected)
            .ok_or_else(|| {
                ChannelError::NotConnected(format!("no connected channel of type '{channel_type}'"))
            })?;
        channel.send(message)
    }

    /// Capabilities of the connected channel of `channel_type`, if the router
    /// carries one.
    pub fn capabilities_of(&self, channel_type: &str) -> Option<ChannelCapabilities> {
        self.channels
            .iter()
            .find(|c| c.channel_type() == channel_type && c.status() == ChannelStatus::Connected)
            .map(|c| c.capabilities())
    }

    /// Deliver a message to the connected channel of `channel_type` and
    /// return its receipt (see [`CommunicationChannel::send_tracked`]).
    pub fn deliver_to_channel(
        &self,
        channel_type: &str,
        message: &ChannelMessage,
    ) -> Result<ChannelReceipt, ChannelError> {
        self.connected_channel(channel_type)?.send_tracked(message)
    }

    /// Whether the connected channel of `channel_type` sends idempotently
    /// ([`CommunicationChannel::idempotent_sends`]). `false` when no such
    /// channel is connected.
    pub fn sends_idempotently(&self, channel_type: &str) -> bool {
        self.connected_channel(channel_type)
            .is_ok_and(|channel| channel.idempotent_sends())
    }

    /// Retract a delivery from the connected channel of `channel_type`.
    pub fn retract_on_channel(
        &self,
        channel_type: &str,
        receipt: &ChannelReceipt,
    ) -> Result<(), ChannelError> {
        self.connected_channel(channel_type)?.retract(receipt)
    }

    fn connected_channel(
        &self,
        channel_type: &str,
    ) -> Result<&dyn CommunicationChannel, ChannelError> {
        self.channels
            .iter()
            .find(|c| c.channel_type() == channel_type && c.status() == ChannelStatus::Connected)
            .map(|c| c.as_ref())
            .ok_or_else(|| {
                ChannelError::NotConnected(format!("no connected channel of type '{channel_type}'"))
            })
    }

    /// Route a message to the most appropriate channel.
    ///
    /// For Critical urgency, sends to ALL connected channels.
    /// For other urgencies, sends to the first connected channel that supports the content.
    /// Returns the MessageId from the first successful send.
    pub fn route(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
        let connected: Vec<&dyn CommunicationChannel> = self
            .channels
            .iter()
            .filter(|c| c.status() == ChannelStatus::Connected)
            .map(|c| c.as_ref())
            .collect();

        if connected.is_empty() {
            return Err(ChannelError::NotConnected(
                "No connected channels available".to_string(),
            ));
        }

        if message.urgency == Urgency::Critical {
            // Critical messages go to ALL channels
            let mut first_id = None;
            let mut last_err = None;
            for channel in &connected {
                match channel.send(message) {
                    Ok(id) => {
                        if first_id.is_none() {
                            first_id = Some(id);
                        }
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }
            if let Some(e) = last_err {
                return Err(e);
            }
            Ok(first_id.unwrap_or_else(MessageId::new))
        } else {
            // Normal messages go to the first suitable channel
            connected[0].send(message)
        }
    }

    /// Subscribe to inbound messages from all channels that support receiving.
    ///
    /// Returns a merged receiver that produces inbound messages from any channel.
    /// Returns None if no channels support inbound messages.
    pub fn subscribe_all(&self) -> Option<tokio::sync::mpsc::Receiver<InboundMessage>> {
        let mut receivers = Vec::new();
        for channel in &self.channels {
            if let Some(rx) = channel.subscribe() {
                receivers.push(rx);
            }
        }

        if receivers.is_empty() {
            return None;
        }

        let (merged_tx, merged_rx) = tokio::sync::mpsc::channel(256);

        for mut rx in receivers {
            let tx = merged_tx.clone();
            tokio::spawn(async move {
                while let Some(msg) = rx.recv().await {
                    if tx.send(msg).await.is_err() {
                        break; // merged receiver dropped
                    }
                }
            });
        }

        Some(merged_rx)
    }

    /// List all registered channels with their status.
    pub fn list_channels(&self) -> Vec<(&str, ChannelStatus, ChannelCapabilities)> {
        self.channels
            .iter()
            .map(|c| (c.channel_type(), c.status(), c.capabilities()))
            .collect()
    }

    /// Access the conversation registry.
    pub fn conversations(&self) -> &ConversationRegistry {
        &self.conversations
    }

    /// Allocate a new conversation context for a task and register the mapping.
    pub fn start_conversation(&self, task_id: &str) -> ConversationContext {
        let conversation_id = Uuid::new_v4().to_string();
        self.conversations.register(&conversation_id, task_id);
        ConversationContext {
            conversation_id,
            thread_id: None,
            channel_type: String::new(),
            reply_to: None,
            chat_kind: None,
        }
    }

    /// Route an inbound message to the associated task session.
    ///
    /// Returns `Some((task_id, message))` if the message's conversation is
    /// registered, or `None` if there is no matching session.
    pub fn route_inbound(&self, msg: InboundMessage) -> Option<(String, InboundMessage)> {
        let conv = msg.conversation.as_ref()?;
        let task_id = self.conversations.lookup_task(&conv.conversation_id)?;
        Some((task_id, msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A mock channel that records sent messages in a shared `Arc<Mutex<Vec>>`.
    ///
    /// The `Arc` is cloned before moving the mock into the router, so the test
    /// retains a handle to inspect delivered messages without unsafe code.
    struct MockChannel {
        channel_type: String,
        channel_status: ChannelStatus,
        sent: Arc<Mutex<Vec<ChannelMessage>>>,
    }

    impl MockChannel {
        fn new(
            channel_type: &str,
            status: ChannelStatus,
            sent: Arc<Mutex<Vec<ChannelMessage>>>,
        ) -> Self {
            Self {
                channel_type: channel_type.to_string(),
                channel_status: status,
                sent,
            }
        }
    }

    impl CommunicationChannel for MockChannel {
        fn channel_type(&self) -> &str {
            &self.channel_type
        }
        fn capabilities(&self) -> ChannelCapabilities {
            ChannelCapabilities::default()
        }
        fn status(&self) -> ChannelStatus {
            self.channel_status.clone()
        }
        fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
            self.sent.lock().unwrap().push(message.clone());
            Ok(message.id.clone())
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_cli_channel_capabilities() {
        let cli = CliChannel;
        let caps = cli.capabilities();
        assert!(caps.rich_content);
        assert!(caps.real_time);
        assert!(!caps.threading);
        assert!(!caps.file_attachments);
        assert_eq!(cli.status(), ChannelStatus::Connected);
        assert_eq!(cli.channel_type(), "cli");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_router_critical_all_channels() {
        let sent1 = Arc::new(Mutex::new(Vec::new()));
        let sent2 = Arc::new(Mutex::new(Vec::new()));

        let ch1 = MockChannel::new("mock1", ChannelStatus::Connected, Arc::clone(&sent1));
        let ch2 = MockChannel::new("mock2", ChannelStatus::Connected, Arc::clone(&sent2));

        let router = ChannelRouter::new(vec![Box::new(ch1), Box::new(ch2)]);

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Critical alert".to_string(),
            urgency: Urgency::Critical,
            title: None,
            category: None,
            conversation: None,
        };

        router.route(&msg).unwrap();

        // Both channels should receive the message
        assert_eq!(sent1.lock().unwrap().len(), 1);
        assert_eq!(sent2.lock().unwrap().len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_router_normal_first_channel() {
        let sent1 = Arc::new(Mutex::new(Vec::new()));
        let sent2 = Arc::new(Mutex::new(Vec::new()));

        let ch1 = MockChannel::new("mock1", ChannelStatus::Connected, Arc::clone(&sent1));
        let ch2 = MockChannel::new("mock2", ChannelStatus::Connected, Arc::clone(&sent2));

        let router = ChannelRouter::new(vec![Box::new(ch1), Box::new(ch2)]);

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Normal update".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        router.route(&msg).unwrap();

        // Only first channel should receive
        assert_eq!(sent1.lock().unwrap().len(), 1);
        assert_eq!(sent2.lock().unwrap().len(), 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_router_skips_disconnected() {
        let sent1 = Arc::new(Mutex::new(Vec::new()));
        let sent2 = Arc::new(Mutex::new(Vec::new()));

        let ch1 = MockChannel::new(
            "disconnected",
            ChannelStatus::Disconnected,
            Arc::clone(&sent1),
        );
        let ch2 = MockChannel::new("connected", ChannelStatus::Connected, Arc::clone(&sent2));

        let router = ChannelRouter::new(vec![Box::new(ch1), Box::new(ch2)]);

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "test".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        router.route(&msg).unwrap();

        assert_eq!(sent1.lock().unwrap().len(), 0);
        assert_eq!(sent2.lock().unwrap().len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_router_no_channels_error() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let router = ChannelRouter::new(vec![Box::new(MockChannel::new(
            "down",
            ChannelStatus::Disconnected,
            sent,
        ))]);

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "test".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };

        assert!(router.route(&msg).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_router_list_channels() {
        let s1 = Arc::new(Mutex::new(Vec::new()));
        let s2 = Arc::new(Mutex::new(Vec::new()));

        let router = ChannelRouter::new(vec![
            Box::new(MockChannel::new("slack", ChannelStatus::Connected, s1)),
            Box::new(MockChannel::new("email", ChannelStatus::Disconnected, s2)),
        ]);

        let channels = router.list_channels();
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].0, "slack");
        assert_eq!(channels[0].1, ChannelStatus::Connected);
        assert_eq!(channels[1].0, "email");
        assert_eq!(channels[1].1, ChannelStatus::Disconnected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_urgency_ordering() {
        assert!(Urgency::Low < Urgency::Normal);
        assert!(Urgency::Normal < Urgency::High);
        assert!(Urgency::High < Urgency::Critical);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_status_display() {
        assert_eq!(ChannelStatus::Connected.to_string(), "connected");
        assert_eq!(ChannelStatus::Disconnected.to_string(), "disconnected");
        assert_eq!(
            ChannelStatus::Error("bad config".to_string()).to_string(),
            "error: bad config"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_cli_only_router() {
        let router = ChannelRouter::cli_only();
        let channels = router.list_channels();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].0, "cli");
        assert_eq!(channels[0].1, ChannelStatus::Connected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_message_id_uniqueness() {
        let id1 = MessageId::new();
        let id2 = MessageId::new();
        assert_ne!(id1, id2);
        assert!(!id1.0.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_message_id_default() {
        let id: MessageId = Default::default();
        assert!(!id.0.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_send_returns_message_id() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let ch = MockChannel::new("test", ChannelStatus::Connected, Arc::clone(&sent));
        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "hello".to_string(),
            urgency: Urgency::Normal,
            title: None,
            category: None,
            conversation: None,
        };
        let returned_id = ch.send(&msg).unwrap();
        assert_eq!(returned_id, msg.id);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_error_display() {
        let err = ChannelError::NotConnected("slack".to_string());
        assert_eq!(err.to_string(), "Channel not connected: slack");

        let err = ChannelError::DeliveryFailed("timeout".to_string());
        assert_eq!(err.to_string(), "Delivery failed: timeout");

        let err = ChannelError::ConfigError("missing token".to_string());
        assert_eq!(err.to_string(), "Configuration error: missing token");

        let err = ChannelError::Other("unknown".to_string());
        assert_eq!(err.to_string(), "Channel error: unknown");

        let err = ChannelError::Unavailable("502".to_string());
        assert_eq!(err.to_string(), "Channel temporarily unavailable: 502");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_an_unavailable_channel_is_worth_retrying() {
        assert!(ChannelError::Unavailable("timeout".to_string()).is_transient());
        for permanent in [
            ChannelError::NotConnected("slack".to_string()),
            ChannelError::DeliveryFailed("400".to_string()),
            ChannelError::ConfigError("token".to_string()),
            ChannelError::Other("id".to_string()),
            ChannelError::Unsupported("delete".to_string()),
        ] {
            assert!(!permanent.is_transient(), "{permanent}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_status_event_serialization() {
        let event = AgentStatusEvent::Working {
            task_id: "task-1".to_string(),
            detail: "compiling".to_string(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Working"));
        assert!(json.contains("task-1"));

        let event = AgentStatusEvent::Heartbeat {
            status: "healthy".to_string(),
        };
        let json = serde_json::to_string(&event).unwrap();
        assert!(json.contains("Heartbeat"));
        assert!(json.contains("healthy"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_conversation_context_default() {
        let ctx = ConversationContext::default();
        assert!(ctx.conversation_id.is_empty());
        assert!(ctx.thread_id.is_none());
        assert!(ctx.channel_type.is_empty());
        assert!(ctx.reply_to.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_inbound_message_serialization() {
        let msg = InboundMessage {
            content: "hello".to_string(),
            sender: "user123".to_string(),
            channel_type: "slack".to_string(),
            conversation: None,
            timestamp: 1234567890,
            platform_user_id: None,
            mentions: Vec::new(),
            reply_to: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let deserialized: InboundMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.content, "hello");
        assert_eq!(deserialized.sender, "user123");
        assert_eq!(deserialized.timestamp, 1234567890);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_subscribe_default_returns_none() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let ch = MockChannel::new("test", ChannelStatus::Connected, sent);
        // MockChannel uses default subscribe() which returns None
        assert!(ch.subscribe().is_none());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_inbound_message_stream() {
        struct InboundMockChannel {
            tx: std::sync::Mutex<Option<tokio::sync::mpsc::Sender<InboundMessage>>>,
        }

        impl CommunicationChannel for InboundMockChannel {
            fn channel_type(&self) -> &str {
                "inbound-mock"
            }
            fn capabilities(&self) -> ChannelCapabilities {
                ChannelCapabilities::default()
            }
            fn status(&self) -> ChannelStatus {
                ChannelStatus::Connected
            }
            fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
                Ok(message.id.clone())
            }
            fn subscribe(&self) -> Option<tokio::sync::mpsc::Receiver<InboundMessage>> {
                let (tx, rx) = tokio::sync::mpsc::channel(16);
                *self.tx.lock().unwrap() = Some(tx);
                Some(rx)
            }
        }

        let channel = InboundMockChannel {
            tx: std::sync::Mutex::new(None),
        };

        let mut rx = channel.subscribe().expect("should return a receiver");
        let tx = channel.tx.lock().unwrap().take().unwrap();

        tx.send(InboundMessage {
            content: "hello from user".to_string(),
            sender: "user1".to_string(),
            channel_type: "inbound-mock".to_string(),
            conversation: None,
            timestamp: 100,
            platform_user_id: None,
            mentions: Vec::new(),
            reply_to: None,
        })
        .await
        .unwrap();

        let msg = rx.recv().await.unwrap();
        assert_eq!(msg.content, "hello from user");
        assert_eq!(msg.sender, "user1");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_channel_router_merged_inbound() {
        // Channel that stores a pre-created receiver and exposes the sender.
        // subscribe() hands out the receiver; the test sends via the sender.
        struct InboundMockChannel2 {
            name: String,
            rx: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<InboundMessage>>>,
            _tx: tokio::sync::mpsc::Sender<InboundMessage>,
        }

        impl CommunicationChannel for InboundMockChannel2 {
            fn channel_type(&self) -> &str {
                &self.name
            }
            fn capabilities(&self) -> ChannelCapabilities {
                ChannelCapabilities::default()
            }
            fn status(&self) -> ChannelStatus {
                ChannelStatus::Connected
            }
            fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
                Ok(message.id.clone())
            }
            fn subscribe(&self) -> Option<tokio::sync::mpsc::Receiver<InboundMessage>> {
                self.rx.lock().unwrap().take()
            }
        }

        let (tx1, rx1) = tokio::sync::mpsc::channel(16);
        let (tx2, rx2) = tokio::sync::mpsc::channel(16);

        let ch1 = InboundMockChannel2 {
            name: "ch1".to_string(),
            rx: std::sync::Mutex::new(Some(rx1)),
            _tx: tx1.clone(),
        };
        let ch2 = InboundMockChannel2 {
            name: "ch2".to_string(),
            rx: std::sync::Mutex::new(Some(rx2)),
            _tx: tx2.clone(),
        };

        let router = ChannelRouter::new(vec![Box::new(ch1), Box::new(ch2)]);
        let mut merged = router.subscribe_all().expect("should have inbound channels");

        tx1.send(InboundMessage {
            content: "from ch1".to_string(),
            sender: "user-a".to_string(),
            channel_type: "ch1".to_string(),
            conversation: None,
            timestamp: 1,
            platform_user_id: None,
            mentions: Vec::new(),
            reply_to: None,
        })
        .await
        .unwrap();

        tx2.send(InboundMessage {
            content: "from ch2".to_string(),
            sender: "user-b".to_string(),
            channel_type: "ch2".to_string(),
            conversation: None,
            timestamp: 2,
            platform_user_id: None,
            mentions: Vec::new(),
            reply_to: None,
        })
        .await
        .unwrap();

        let mut received = Vec::new();
        // Use a timeout to avoid hanging if something goes wrong
        for _ in 0..2 {
            let msg = tokio::time::timeout(std::time::Duration::from_secs(1), merged.recv())
                .await
                .expect("timeout")
                .expect("channel closed");
            received.push(msg.content);
        }

        received.sort();
        assert_eq!(received, vec!["from ch1", "from ch2"]);
    }

    // --- ConversationRegistry tests ---

    #[test]
    #[serial_test::parallel(env)]
    fn test_conversation_registry_register_and_lookup() {
        let registry = ConversationRegistry::new();
        registry.register("conv-1", "task-A");
        registry.register("conv-2", "task-B");

        assert_eq!(registry.lookup_task("conv-1"), Some("task-A".to_string()));
        assert_eq!(registry.lookup_task("conv-2"), Some("task-B".to_string()));
        assert_eq!(registry.lookup_task("conv-3"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_conversation_registry_unregister() {
        let registry = ConversationRegistry::new();
        registry.register("conv-1", "task-A");

        let removed = registry.unregister("conv-1");
        assert_eq!(removed, Some("task-A".to_string()));
        assert_eq!(registry.lookup_task("conv-1"), None);

        // Unregistering a non-existent entry returns None
        assert_eq!(registry.unregister("conv-1"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_conversation_registry_list() {
        let registry = ConversationRegistry::new();
        assert!(registry.list().is_empty());

        registry.register("conv-1", "task-A");
        registry.register("conv-2", "task-B");

        let mut entries = registry.list();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                ("conv-1".to_string(), "task-A".to_string()),
                ("conv-2".to_string(), "task-B".to_string()),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_conversation_registry_overwrite() {
        let registry = ConversationRegistry::new();
        registry.register("conv-1", "task-A");
        registry.register("conv-1", "task-B");

        assert_eq!(registry.lookup_task("conv-1"), Some("task-B".to_string()));
    }

    // --- ChannelRouter conversation routing tests ---

    #[test]
    #[serial_test::parallel(env)]
    fn test_router_start_conversation() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let ch = MockChannel::new("mock", ChannelStatus::Connected, sent);
        let router = ChannelRouter::new(vec![Box::new(ch)]);

        let ctx = router.start_conversation("task-42");

        // The conversation should be registered
        assert_eq!(
            router.conversations().lookup_task(&ctx.conversation_id),
            Some("task-42".to_string())
        );
        // thread_id starts as None (no platform thread yet)
        assert!(ctx.thread_id.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_router_route_inbound_known_conversation() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let ch = MockChannel::new("mock", ChannelStatus::Connected, sent);
        let router = ChannelRouter::new(vec![Box::new(ch)]);

        router.conversations().register("conv-abc", "task-99");

        let msg = InboundMessage {
            content: "user reply".to_string(),
            sender: "user-1".to_string(),
            platform_user_id: Some("user-1".to_string()),
            channel_type: "slack".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "conv-abc".to_string(),
                thread_id: Some("1700000001.000100".to_string()),
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
            timestamp: 100,
            mentions: Vec::new(),
            reply_to: None,
        };

        let result = router.route_inbound(msg);
        assert!(result.is_some());
        let (task_id, routed_msg) = result.unwrap();
        assert_eq!(task_id, "task-99");
        assert_eq!(routed_msg.content, "user reply");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_router_route_inbound_unknown_conversation() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let ch = MockChannel::new("mock", ChannelStatus::Connected, sent);
        let router = ChannelRouter::new(vec![Box::new(ch)]);

        let msg = InboundMessage {
            content: "orphan message".to_string(),
            sender: "user-1".to_string(),
            platform_user_id: None,
            channel_type: "slack".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "conv-unknown".to_string(),
                thread_id: None,
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
            timestamp: 200,
            mentions: Vec::new(),
            reply_to: None,
        };

        assert!(router.route_inbound(msg).is_none());
    }

    /// The concrete channel implementations, built the way the router builds
    /// them, so the capability assertions below are about the real types.
    fn concrete_channels() -> Vec<Box<dyn CommunicationChannel>> {
        vec![
            Box::new(CliChannel),
            Box::new(crate::webui_channel::WebUiChannel::with_capacity(4).0),
            Box::new(RestApiChannel),
            Box::new(LauncherChannel),
            Box::new(TrayChannel),
            Box::new(crate::slack_channel::SlackChannel::new(
                "https://hooks.slack.invalid/services/T/B/X".to_string(),
            )),
            Box::new(crate::telegram_channel::TelegramChannel::from_api(
                std::sync::Arc::new(ah_bot_manager::MockTelegramApiClient::new()),
                "-1001".to_string(),
            )),
            Box::new(crate::email_channel::EmailChannel::new(
                "smtp.invalid".to_string(),
                "agent@harbor.invalid".to_string(),
                "user@harbor.invalid".to_string(),
            )),
        ]
    }

    /// An annotated feedback request: one mockup image, which the WebUI offers
    /// a drawing surface over.
    fn annotated_request_needs() -> Vec<ChannelCapability> {
        let request: ah_rest_api_contract::CreateFeedbackRequest =
            serde_json::from_value(serde_json::json!({
                "type": "question",
                "question": "Is this the checkout you meant?",
                "attachments": [{ "id": "checkout", "type": "image", "src": "assets/checkout.png" }]
            }))
            .expect("annotated request parses");
        request.surface_needs()
    }

    /// ChannelCapabilities carries annotation alongside rich content and
    /// attachments, and a channel that lacks it reports so rather than
    /// defaulting to true.
    ///
    /// Asserted over every concrete channel: each one's declared annotation
    /// capability decides whether it serves an annotated request, and the
    /// channels that render rich content without a drawing surface (Slack,
    /// Telegram, email, the terminal) refuse it with exactly `annotation`
    /// unmet. A capability set that never mentions annotation — the default,
    /// or a payload serialized before the field existed — has none. Fails if
    /// deliverability is guessed from `supports_rich_content`, which is true
    /// of channels that cannot let a user draw.
    ///
    /// @tag ah-rest-server
    /// @spec specs/Communication-Channels.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_channel_capabilities_express_annotation() {
        let needs = annotated_request_needs();
        assert!(
            needs.contains(&ChannelCapability::Annotation),
            "an image attachment makes the request annotated: {needs:?}"
        );

        // Absent means absent: neither the default nor a legacy payload
        // without the field grants annotation.
        let default = ChannelCapabilities::default();
        assert!(!default.annotation);
        assert!(!default.supports(ChannelCapability::Annotation));
        let legacy: ChannelCapabilities = serde_json::from_value(serde_json::json!({
            "rich_content": true, "real_time": true, "threading": true, "file_attachments": true
        }))
        .expect("pre-annotation capability payloads still parse");
        assert!(legacy.rich_content && !legacy.annotation);
        assert_eq!(
            legacy.unmet(&[ChannelCapability::Annotation]),
            vec![ChannelCapability::Annotation]
        );

        let mut rich_without_annotation = Vec::new();
        let mut annotating = Vec::new();
        for channel in concrete_channels() {
            let caps = channel.capabilities();
            let id = channel.channel_type().to_string();
            assert_eq!(
                caps.supports(ChannelCapability::Annotation),
                caps.annotation,
                "{id}: supports() must read the declared field"
            );
            // Deliverability of the annotation half of the request follows
            // the annotation field and nothing else.
            assert_eq!(
                caps.unmet(&needs).contains(&ChannelCapability::Annotation),
                !caps.annotation,
                "{id}: annotation decides whether annotation is unmet"
            );
            if caps.annotation {
                annotating.push(id);
            } else if caps.rich_content {
                // The case a rich_content heuristic gets wrong.
                assert!(
                    !caps.serves(&needs),
                    "{id} cannot serve an annotated request"
                );
                rich_without_annotation.push(id);
            }
        }
        rich_without_annotation.sort();
        annotating.sort();
        assert_eq!(
            rich_without_annotation,
            vec!["cli", "email", "slack", "telegram"],
            "rich content without a drawing surface"
        );
        assert_eq!(annotating, vec!["launcher", "rest_api", "webui"]);
    }

    /// The launcher and the tray appear in the channel set with the
    /// capabilities they actually have, asserted over the set rather than for
    /// one of them.
    ///
    /// The built-in set is exactly CLI, WebUI, REST API, launcher and tray;
    /// each entry agrees with its concrete channel type; the launcher, whose
    /// requests the Agent Harbor app serves, has every feedback capability,
    /// and the tray, a menu line and a link, has none of them. Fails if the
    /// expected dominant entry point is absent from the model that decides how
    /// to answer it.
    ///
    /// @tag ah-rest-server
    /// @spec specs/Communication-Channels.md
    /// @spec specs/Slint-Tier1-Launcher-PRD.md
    #[test]
    #[serial_test::parallel(env)]
    fn test_the_launcher_and_the_tray_are_capability_modelled_channels() {
        let set = builtin_channels();
        let ids: Vec<&str> = set.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, vec!["cli", "webui", "rest_api", "launcher", "tray"]);

        // Every built-in entry is the declaration of a real channel type.
        let concrete: HashMap<String, ChannelCapabilities> = concrete_channels()
            .iter()
            .map(|channel| (channel.channel_type().to_string(), channel.capabilities()))
            .collect();
        for (id, caps) in &set {
            assert_eq!(
                concrete.get(*id),
                Some(caps),
                "{id}: the built-in set and the channel type disagree"
            );
            assert_eq!(builtin_channel_capabilities(id).as_ref(), Some(caps));
        }
        assert_eq!(builtin_channel_capabilities("slack"), None);

        // Feedback capabilities per channel, over the whole set.
        let expected: HashMap<&str, Vec<ChannelCapability>> = HashMap::from([
            (
                "cli",
                vec![
                    ChannelCapability::RichContent,
                    ChannelCapability::InlineReply,
                ],
            ),
            ("webui", ChannelCapability::ALL.to_vec()),
            ("rest_api", ChannelCapability::ALL.to_vec()),
            ("launcher", ChannelCapability::ALL.to_vec()),
            ("tray", vec![]),
        ]);
        for (id, caps) in &set {
            let supported: Vec<ChannelCapability> = ChannelCapability::ALL
                .into_iter()
                .filter(|capability| caps.supports(*capability))
                .collect();
            assert_eq!(&supported, &expected[id], "{id}");
        }

        // The richest request there is: a variant comparison of annotatable
        // mockups with an interactive page.
        let richest = ChannelCapability::ALL;
        let launcher = &set.iter().find(|(id, _)| *id == "launcher").expect("launcher").1;
        let tray = &set.iter().find(|(id, _)| *id == "tray").expect("tray").1;
        assert!(launcher.serves(&richest), "the launcher is served in full");
        assert_eq!(
            tray.unmet(&richest),
            richest.to_vec(),
            "the tray only announces"
        );
        assert!(
            tray.real_time,
            "the tray is live: it shows announcements as they arrive"
        );
        assert_eq!(LauncherChannel.status(), ChannelStatus::Connected);
        assert_eq!(TrayChannel.channel_type(), builtin_channel::TRAY);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_router_route_inbound_no_conversation_context() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let ch = MockChannel::new("mock", ChannelStatus::Connected, sent);
        let router = ChannelRouter::new(vec![Box::new(ch)]);

        let msg = InboundMessage {
            content: "no context".to_string(),
            sender: "user-1".to_string(),
            channel_type: "cli".to_string(),
            conversation: None,
            timestamp: 300,
            platform_user_id: None,
            mentions: Vec::new(),
            reply_to: None,
        };

        assert!(router.route_inbound(msg).is_none());
    }
}

/// Integration tests exercising the full notification pipeline.
#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::heartbeat::{HeartbeatConfig, HeartbeatResult, HeartbeatScheduler};
    use crate::status_reporter::StatusReporter;
    use crate::webui_channel::WebUiChannel;
    use std::sync::Arc;

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_full_pipeline_status_to_webui() {
        // Create WebUI channel with broadcast
        let (webui, mut receiver) = WebUiChannel::with_capacity(16);

        // Create router with WebUI channel
        let router = ChannelRouter::new(vec![Box::new(webui)]);

        // Create status reporter
        let reporter = StatusReporter::with_router(router);

        // Emit a status event
        let event = AgentStatusEvent::Completed {
            task_id: "task-42".to_string(),
            summary: "All tests pass".to_string(),
        };

        let result = reporter.report(&event);
        assert!(result.is_some());
        assert!(result.unwrap().is_ok());

        // Verify WebUI broadcast received the notification
        let notification = receiver.try_recv().unwrap();
        assert!(notification.content.contains("All tests pass"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_heartbeat_e2e_suppression_with_webui() {
        let (webui, mut receiver) = WebUiChannel::with_capacity(16);
        let router = ChannelRouter::new(vec![Box::new(webui)]);
        let reporter = Arc::new(StatusReporter::with_router(router));

        let scheduler = HeartbeatScheduler::new(
            HeartbeatConfig::default(),
            reporter,
            Box::new(|| HeartbeatResult::Ok("All good".to_string())),
        );

        scheduler.run_check();

        // Should be suppressed -- nothing in the broadcast
        assert!(
            receiver.try_recv().is_err(),
            "Short Ok should be suppressed"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn test_multi_channel_critical_delivery() {
        use std::sync::{Arc, Mutex};

        let (webui, mut webui_rx) = WebUiChannel::with_capacity(16);

        // Use a mock channel that records sends (SlackChannel's status() check
        // requires a real Slack webhook URL, so we use a generic mock instead).
        let mock_sent = Arc::new(Mutex::new(Vec::new()));
        struct RecordingChannel {
            sent: Arc<Mutex<Vec<ChannelMessage>>>,
        }
        impl CommunicationChannel for RecordingChannel {
            fn channel_type(&self) -> &str {
                "mock-slack"
            }
            fn capabilities(&self) -> ChannelCapabilities {
                ChannelCapabilities::default()
            }
            fn status(&self) -> ChannelStatus {
                ChannelStatus::Connected
            }
            fn send(&self, message: &ChannelMessage) -> Result<MessageId, ChannelError> {
                self.sent.lock().unwrap().push(message.clone());
                Ok(message.id.clone())
            }
        }

        let mock_channel = RecordingChannel {
            sent: Arc::clone(&mock_sent),
        };

        let router = ChannelRouter::new(vec![Box::new(webui), Box::new(mock_channel)]);

        let msg = ChannelMessage {
            id: MessageId::new(),
            content: "Server down!".to_string(),
            urgency: Urgency::Critical,
            title: Some("Emergency".to_string()),
            category: None,
            conversation: None,
        };

        router.route(&msg).unwrap();

        // Both should receive (Critical goes to all channels)
        assert!(webui_rx.try_recv().is_ok(), "WebUI should receive critical");
        assert_eq!(
            mock_sent.lock().unwrap().len(),
            1,
            "Mock Slack should receive critical"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_conversation_routing_e2e() {
        let router = ChannelRouter::cli_only();

        // Register a conversation
        router.conversations().register("conv-123", "task-42");

        // Simulate inbound message with conversation context
        let inbound = InboundMessage {
            content: "Yes, approve the merge".to_string(),
            sender: "user123".to_string(),
            platform_user_id: Some("user123".to_string()),
            channel_type: "slack".to_string(),
            conversation: Some(ConversationContext {
                conversation_id: "conv-123".to_string(),
                thread_id: None,
                channel_type: "slack".to_string(),
                reply_to: None,
                chat_kind: None,
            }),
            timestamp: 1700000000,
            mentions: Vec::new(),
            reply_to: None,
        };

        let routed = router.route_inbound(inbound);
        assert!(routed.is_some());
        let (task_id, _msg) = routed.unwrap();
        assert_eq!(task_id, "task-42");
    }
}
