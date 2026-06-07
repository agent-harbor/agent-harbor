// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The network-agnostic `ConversationalChannel` trait that every chat
//! adapter (Telegram, Slack, Discord, Teams, Zulip, ...) implements.
//!
//! M6 skeleton: the trait shape and supporting enums land here as a
//! pure-Rust contract.  The dispatcher and supervisor continue to call
//! the older [`crate::telegram_api::TelegramApiClient`] surface directly
//! for now — the abstraction is exercised by the integration tests'
//! doctest and consumed by the REST onboarding handler so we can prove
//! the Telegram impl satisfies the shape.  M7+ refactors the dispatcher
//! to consume `ConversationalChannel` directly.
//!
//! Most methods that exist for forward-compatibility (history fetch,
//! thread fetch, RBAC, search) currently return `unimplemented!()` or
//! sensible defaults — the M6 cut only needs the metadata accessors and
//! the deep-link onboarding plumbing to compile and round-trip.

#![allow(missing_docs)]

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// The conversation unit a network exposes: a sliding-window stream of
/// messages (Telegram/Slack/Discord/Zulip) versus a bounded thread
/// (GitHub/Jira/Linear issues).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConversationUnit {
    /// Recent messages in a room/channel form a sliding window the
    /// dispatcher tails and buffers.
    SlidingWindow,
    /// A discrete container (issue, PR, page) with a body + an
    /// append-only list of comments.
    BoundedThread,
}

/// Outbound body format the dispatcher must render the agent's
/// canonical reply into before sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BodyFormat {
    /// Plain text — no markup interpretation.
    PlainText,
    /// Telegram's MarkdownV2 dialect.
    MarkdownV2,
    /// Telegram-flavoured HTML (a subset of HTML).
    Html,
    /// Slack's mrkdwn dialect.
    SlackMrkdwn,
    /// Slack's Block Kit structured JSON (preferred over mrkdwn for
    /// rich agent replies).  See `adapters::slack::block_kit`.
    SlackBlockKit,
    /// CommonMark / GitHub-flavoured Markdown.
    GfmMarkdown,
    /// Email-Channel M1: multipart MIME body — `text/plain` plus an
    /// optional `text/html` alternative.  The dispatcher renders the
    /// agent's canonical Markdown into both legs.
    EmailMultipart,
    /// WhatsApp-Channel M1: WhatsApp's basic Markdown dialect.  Per the
    /// Cloud API's documentation
    /// (<https://developers.facebook.com/docs/whatsapp/cloud-api/messages/text-messages>),
    /// the message body accepts a small set of inline tokens:
    /// `*bold*`, `_italic_`, `~strikethrough~`, and `` `code` `` /
    /// triple-backtick block-quoted code.  Distinct from
    /// [`Self::GfmMarkdown`] (link/list/image syntax is not honoured)
    /// and from [`Self::MarkdownV2`] (no MTProto-specific entities).
    Markdown,
    /// Matrix-Channel M1: an `m.room.message` event of
    /// `msgtype = "m.text"` with a plain-text `body` and (optionally) an
    /// HTML `formatted_body` (`format = "org.matrix.custom.html"`).  The
    /// dispatcher renders the agent's canonical Markdown into both legs
    /// so Matrix clients that don't render HTML still see the plain
    /// text.  Distinct from [`Self::Html`] (which is Telegram-flavoured
    /// HTML) and from [`Self::GfmMarkdown`] (Matrix HTML is a subset of
    /// HTML, not the GitHub-style Markdown reference).  See
    /// <https://spec.matrix.org/latest/client-server-api/#mtext>.
    MatrixMessage,
}

/// How a network identifies "this message is addressed to the bot".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MentionResolution {
    /// `@<bot_handle>` substring match in the message body.
    AtHandle(String),
    /// Plain substring match against the bot's configured handle (or
    /// any rendered variant the network uses — e.g. GitHub's
    /// `@<slug>[bot]`).  Distinct from [`Self::AtHandle`] in that the
    /// adapter owns the rendering rule, not the dispatcher.  GitHub
    /// uses this because the bot handle published in comment bodies
    /// (e.g. `@agent-harbor[bot]`) is computed from the App's
    /// configured slug + the platform's `[bot]` suffix convention.
    StringMatch {
        /// Bot handle as the platform displays it (no leading `@`).
        /// GitHub: `"<slug>[bot]"` (or `"<slug>"` — both forms appear
        /// in user-typed mentions and both must match).
        bot_handle: String,
    },
    /// Network-supplied entity list (Slack mentions, Discord
    /// `mentions[]`).
    EntityList,
    /// DMs are inherently bot-addressed; no mention detection needed.
    DirectMessage,
    /// Webhook payload includes a structured field at `field_path`
    /// whose value (the bot's platform user id) the dispatcher should
    /// match against to detect addressing.  Slack uses
    /// `authorizations.0.user_id` in event envelopes.
    StructuredField {
        /// Dotted JSON path to the field carrying the bot's user id.
        field_path: String,
        /// Expected value (the bot's platform user id) — adapters
        /// fill this from the install's bot identity.  Empty when
        /// the adapter performs the comparison dynamically.
        match_value: String,
    },
    /// The network only delivers events that already address the bot
    /// (Linear `AppUserNotification`, MS Teams channel-default privacy
    /// mode).  No string-scan or structured-field comparison required —
    /// the classifier short-circuits to "invoke" on every inbound.
    EventDriven,
    /// Email-Channel M1: the bot's mailbox address appears in the
    /// `To:` or `Cc:` header of the inbound message.  No body scan —
    /// the transport layer's recipient field IS the addressing.  The
    /// classifier short-circuits to "invoke" on every inbound that
    /// passes the recipient-match.
    Addressed,
}

/// Installation auth model — how the bot/app obtains credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallationAuthModel {
    /// A long-lived bot token (Telegram, Discord).
    BotToken,
    /// OAuth installation per workspace / org.
    OAuthInstall,
    /// Microsoft Entra app + admin consent (Teams).
    AppRegistration,
    /// Self-hosted webhook with shared-secret signing.
    WebhookSecret,
    /// OAuth 2.0 with refresh — Slack (Sign-in-with-Slack), Atlassian,
    /// GitLab, Discord (Sign in with Discord), Notion, etc.  Adapters
    /// declare the authorize/token endpoints + the scopes they need so
    /// the supervisor can drive the OAuth flow uniformly.
    OAuthWithRefresh {
        /// Per-network authorize endpoint
        /// (`https://slack.com/oauth/v2/authorize` for Slack).
        authorize_url: String,
        /// Per-network token endpoint
        /// (`https://slack.com/api/oauth.v2.access` for Slack).
        token_url: String,
        /// OAuth scopes the adapter requests.
        scopes: Vec<String>,
    },
    /// GitHub App-style installation auth (also: GitLab Apps in the
    /// "private installation" mode, and any future "App PEM signs a
    /// JWT, that JWT mints per-install short-lived tokens" provider).
    ///
    /// Operationally:
    ///
    /// 1. AH server loads a single PEM private key from
    ///    `app_pem_path` (mounted at deploy time by the infra
    ///    pipeline).  The same PEM signs every install's JWT — the
    ///    App is the credential, not the install.
    /// 2. To call a per-install endpoint, the adapter mints an
    ///    `app_id`-claimed RS256 JWT (~10-minute TTL) and trades it
    ///    at `POST /app/installations/{installation_id}/access_tokens`
    ///    for a short-lived installation token (~1-hour TTL).
    /// 3. The install row carries the `installation_id` under the
    ///    JSON path named by `installation_id_field` (e.g.
    ///    `install_metadata.installation_id`).
    ///
    /// `chat_org_installs.access_token_enc` is unused on the inbound
    /// path because the token is minted on demand; outbound callers
    /// cache it under a per-`(app_id, installation_id)` key in the
    /// adapter's process memory.
    GitHubAppLike {
        /// Filesystem path the AH server reads the App's PEM private
        /// key from at boot.  Mirrors GitHub's deployment convention
        /// (`/run/agent-harbor/github-app.pem`).
        app_pem_path: String,
        /// Dotted JSON path inside `install_metadata` carrying the
        /// per-install id the adapter trades the App JWT for an
        /// access token (`"installation.id"` on GitHub).
        installation_id_field: String,
    },
    /// Email-Channel M1: paired IMAP + SMTP credentials, both
    /// envelope-encrypted under the per-tenant DEK.  The supervisor
    /// authenticates to IMAP for inbound polling and to SMTP for
    /// outbound replies.  Onboarding (M2) inserts the credentials
    /// after validating them via an IMAP LOGIN + SMTP MAIL FROM
    /// ping.
    EmailMailbox,
    /// IRC-Channel M1: generic credential pair (e.g. SASL PLAIN
    /// nick + password).  Envelope-encrypted under the per-tenant DEK
    /// in production; M1 carries credentials in `install.extra` for the
    /// integration tests.  Distinct from [`Self::BotToken`] because
    /// the credential is a `(username, password)` pair, not a single
    /// long-lived token.
    Credentials,
    /// Zulip-Channel M1: long-lived API key issued to a bot account.
    /// Zulip bot accounts get a stable API key from the realm's bot-list
    /// admin screen; the API uses HTTP Basic auth with
    /// `<bot_email>:<bot_api_key>`.  Distinct from [`Self::BotToken`]
    /// because the credential is an `(email, api_key)` pair rather than
    /// a single bearer token, and distinct from [`Self::Credentials`]
    /// because the key is meant for an automation account (bot user)
    /// rather than a human SASL identity.  Envelope-encrypted under the
    /// per-tenant DEK in production; M1's integration tests carry the
    /// key in `install.extra` as plaintext for fixture seeding.
    ApiKey,
    /// Matrix-Channel M1: long-lived per-device access token issued by
    /// the homeserver's `/login` endpoint.  Matrix bot accounts log in
    /// with `(user, password)` once and receive an access token + device
    /// id; subsequent API calls authenticate with `Bearer <access_token>`.
    /// Distinct from [`Self::BotToken`] because Matrix's token is
    /// device-scoped (not account-scoped) and from [`Self::ApiKey`]
    /// because the token is delivered via a bearer header (not HTTP
    /// Basic).  Envelope-encrypted under the per-tenant DEK in
    /// production; M1's integration tests carry the token in
    /// `install.extra` as plaintext for fixture seeding.
    AccessToken,
}

/// Webhook signature verification scheme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WebhookSignatureScheme {
    /// No signature; the secret in the URL path is the only auth gate
    /// (Telegram, GitHub's older webhook style without HMAC).
    SecretInPath,
    /// HMAC-SHA256 over the body with a shared secret in a header.
    ///
    /// Slack uses a `v0:<timestamp>:<body>` canonical string and
    /// publishes the digest as `v0=<hex>` in the
    /// `X-Slack-Signature` header.  Other networks may use raw hex
    /// without prefix in a differently-named header — the per-adapter
    /// verifier owns the exact byte layout; this variant just carries
    /// the routing-time metadata.
    HmacSha256 {
        /// Name of the HTTP header that carries the signature
        /// (e.g. `"X-Slack-Signature"`).
        header: String,
        /// Where the verification secret lives.
        secret_source: SecretSource,
    },
    /// Per-platform proprietary scheme (no built-in variant fits).
    Custom,
    /// Email-Channel M1: no webhook at all.  The IMAP-pull inbound
    /// transport is the only path; the dispatcher dedup-keys on
    /// `Message-ID` extracted from the parsed envelope.  M3's
    /// relay-mode fallback (SendGrid / Mailgun / Postmark Inbound
    /// Parse) will introduce per-relay variants here.
    NoWebhook,
}

/// Where the verification secret used by [`WebhookSignatureScheme::HmacSha256`]
/// is sourced from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretSource {
    /// Per-install signing secret stored on the `chat_org_installs`
    /// row (Slack signing secret, GitHub App webhook secret).
    OrgInstall,
    /// Per-row `webhook_secret` from the `channels` table.
    ChannelRow,
    /// A static, network-wide secret loaded from server config.
    StaticConfig,
}

/// Strategy for binding an end-user to AH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnboardingStrategy {
    /// Telegram-style: render `t.me/<bot>?start=<jwt>` and let the user
    /// tap it.  The platform invokes `/start <jwt>` on the bot.
    DeepLink {
        /// Pre-rendered URL the WebUI should display.
        url: String,
    },
    /// Slack/Discord/Teams: redirect the browser to the platform's OAuth
    /// authorization endpoint.
    OAuthRedirect {
        /// Pre-rendered URL the WebUI should redirect to.
        url: String,
    },
    /// SAML — the WebUI mints a relay state and redirects to the SAML
    /// IdP.
    SamlRelayState {
        /// Opaque relay-state string.
        relay_state: String,
    },
}

/// Recommended inbound transport on first install.  Tenants may flip
/// where the network supports multiple (Slack: Events vs. Socket Mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InboundTransport {
    /// Long-poll via `getUpdates` (Telegram default).
    LongPoll,
    /// HTTPS webhook delivery (Telegram via setWebhook, GitHub,
    /// GitLab).
    Webhook,
    /// Persistent WebSocket / gateway connection (Discord, Slack Socket
    /// Mode).
    Gateway,
    /// Email-Channel M1: long-lived IMAP IDLE connection (or
    /// HTTP-API poll loop, in the M1 Mailpit integration tests) per
    /// install's mailbox.  The supervisor owns one task per install;
    /// each new UID triggers a fetch + parse + DKIM-verify + dispatch.
    MailboxPoll,
    /// IRC-Channel M1: long-lived TCP (or TLS in M3) connection per
    /// install — the fifth `InboundTransport` class.  Distinct from
    /// [`Self::Gateway`] (Discord / Slack Socket Mode WebSocket) and
    /// [`Self::MailboxPoll`] (IMAP IDLE) because IRC carries its own
    /// line-based wire protocol with PING/PONG liveness, server-side
    /// JOIN/PART echoes, and SASL handshakes.  The
    /// `IrcGatewaySupervisor` owns one [`super::ConversationalChannel`]
    /// adapter per install + one reader task that decodes
    /// [`super::ConversationalChannel`]-agnostic events.
    IrcGateway,
}

/// What attention model the network supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttentionCapability {
    /// The bot reads every message in the room and acts when mentioned
    /// (Telegram, Slack, Discord, Zulip when granted bot scope).
    FullReadActOnMention,
    /// The bot only sees messages where it was mentioned + must backfill
    /// recent history on each invocation (Teams default).
    MentionOnlyBackfillOnInvoke,
}

/// Per-tenant installation row.  M6 uses a small subset; expanded in M7.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrgInstall {
    /// Numeric / UUID row id.
    pub id: String,
    /// `"telegram"` / `"slack"` / `"discord"` / ...
    pub channel_type: String,
    /// Bot handle as the platform reports it (no `@`).
    pub bot_handle: String,
    /// Tenant the install belongs to.
    pub tenant_id: String,
    /// Free-form per-network state (workspace_id, oauth tokens,
    /// installation_id, ...).  Stored as a JSON object so M6's skeleton
    /// doesn't have to name them all.
    #[serde(default)]
    pub extra: HashMap<String, serde_json::Value>,
}

/// Network-agnostic inbound message shape.  Mirrors the M0
/// `ah_core::communication::InboundMessage` but explicitly carries the
/// `channel_type` so cross-network dispatch is trivial.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundMessage {
    /// Network identifier.
    pub channel_type: String,
    /// Platform-side message id (string form).
    pub platform_message_id: String,
    /// Where the message came from (chat id / room id).
    pub platform_chat_id: String,
    /// Who sent it.
    pub platform_user_id: String,
    /// Best-effort author handle / display name.
    pub author_display: Option<String>,
    /// Message body in the network's native body format.
    pub body: String,
    /// Unix-seconds timestamp.
    pub timestamp: i64,
    /// Optional thread / parent message id when the network threads.
    pub thread_ref: Option<String>,
}

/// Network-agnostic outbound message shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboundMessage {
    /// Where to deliver (chat id / room id).
    pub platform_chat_id: String,
    /// Body — already rendered into the network's [`BodyFormat`].
    pub body: String,
    /// Optional thread / reply-to context.
    pub thread_ref: Option<String>,
}

/// Snapshot of a bounded thread (issue / PR / page).  Filled by
/// adapters whose [`ConversationUnit`] is [`ConversationUnit::BoundedThread`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundedThread {
    /// Title / subject.
    pub title: String,
    /// Body of the thread.
    pub body: String,
    /// Append-only list of comments (most-recent last by convention).
    pub comments: Vec<InboundMessage>,
    /// Per-platform metadata (state, author, labels, URLs, ...).
    /// Adapter-defined string→string map; the agent treats values as
    /// opaque hints in its prompt.  GitHub populates `state`,
    /// `author`, `html_url`, `created_at`, plus the thread kind
    /// (`"issue"` | `"pull_request"` | `"discussion"`).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
    /// Platform id of the comment that triggered the current
    /// invocation, when known.  The dispatcher uses this so the agent
    /// can resolve "which comment am I responding to" deterministically
    /// across truncation; in the M1 truncation policy this comment is
    /// preserved even when older comments are dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_message: Option<String>,
}

/// Reference identifying a bounded thread.  Opaque to the dispatcher;
/// each adapter shapes it to its own URL scheme.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadRef {
    /// Adapter-specific id (e.g. `"owner/repo/issues/42"`).
    pub id: String,
}

/// Zulip-Channel M1: context the dispatcher hands to
/// [`ConversationalChannel::conversation_unit_for`] so the adapter can
/// pick the right conversation unit per inbound (stream vs. topic vs.
/// DM).  This is the FIRST adapter to use a context-aware unit — Zulip's
/// `stream:topic` model behaves like a sliding window at the stream
/// level but like a bounded thread at the topic level.  Other adapters
/// ignore the context (their [`Self::conversation_unit_for`] default
/// falls back to [`Self::conversation_unit`]).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextRef {
    /// Platform stream id when the inbound is a stream message.  Zulip
    /// streams correspond to Slack channels.  `None` for DMs.
    pub stream_id: Option<u64>,
    /// Topic subject when the inbound is a stream message in a topic.
    /// Zulip topics are the per-stream conversation containers.  `None`
    /// for DMs and for stream messages without a topic (which Zulip's
    /// realm policy may or may not allow).
    pub topic: Option<String>,
    /// User ids on the DM thread when the inbound is a Zulip DM.
    /// `None` for stream messages.
    pub dm_users: Option<Vec<u64>>,
}

/// Search query shape passed to [`ConversationalChannel::search_messages`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSearchQuery {
    /// Free-text query.
    pub query: String,
    /// Optional channel / room restriction.
    pub room_id: Option<String>,
    /// Optional author restriction.
    pub author_id: Option<String>,
    /// Cap on result count.
    pub limit: Option<usize>,
}

/// Error type returned by [`ConversationalChannel`] methods.
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    /// Transport / HTTP error.
    #[error("transport error: {0}")]
    Transport(String),
    /// Platform rejected the request.
    #[error("platform rejected request: {0}")]
    PlatformRejected(String),
    /// Method is not implemented for this adapter.
    #[error("method not supported by this adapter")]
    NotSupported,
}

/// Headers map used by [`ConversationalChannel::extract_delivery_id`].
pub type HeaderMap = HashMap<String, String>;

/// The network-agnostic contract every chat adapter implements.
///
/// M6 ships this as a trait skeleton: methods exercised by the M6
/// onboarding handler (`channel_type`, `conversation_unit`,
/// `body_format`, `mention_resolution`, `bot_handle`, `user_onboarding`,
/// `open_user_chat_url`) return real per-adapter values; the rest have
/// `unimplemented!()` defaults and are fleshed out in M7+ as the
/// dispatcher gains direct dependence on this trait.
///
/// # Example: Telegram impl
///
/// ```
/// use ah_bot_manager::{
///     ConversationalChannel, OnboardingStrategy, OrgInstall, RealTelegramApiClient,
/// };
/// use std::collections::HashMap;
///
/// let client = RealTelegramApiClient::new("dummy-token");
/// let install = OrgInstall {
///     id: "ch-1".to_string(),
///     channel_type: "telegram".to_string(),
///     bot_handle: "AgentHarborBot".to_string(),
///     tenant_id: "11111111-1111-1111-1111-111111111111".to_string(),
///     extra: HashMap::new(),
/// };
///
/// // Channel-type metadata is constant per-adapter.
/// assert_eq!(client.channel_type(), "telegram");
///
/// // Deep-link onboarding round-trip: pass a JWT and the adapter
/// // renders the `t.me/<bot>?start=<token>` URL.
/// match client.user_onboarding(&install, "tok-123") {
///     OnboardingStrategy::DeepLink { url } => {
///         assert_eq!(url, "https://t.me/AgentHarborBot?start=tok-123");
///     }
///     _ => panic!("Telegram impl must return DeepLink"),
/// }
///
/// // "Open chat" URL — used by the WebUI's "Online" indicator click
/// // handler.  No payload, just the bot's t.me page.
/// assert_eq!(
///     client.open_user_chat_url(&install),
///     "https://t.me/AgentHarborBot"
/// );
/// ```
pub trait ConversationalChannel: Send + Sync {
    /// Channel-type identifier (`"telegram"`, `"slack"`, ...).
    fn channel_type(&self) -> &str;

    /// The conversation unit this network exposes.
    fn conversation_unit(&self) -> ConversationUnit;

    /// Zulip-Channel M1: context-aware variant of
    /// [`Self::conversation_unit`].  The dispatcher hands the adapter
    /// an optional [`ContextRef`] describing the inbound (stream id,
    /// topic, DM peers).  Adapters that don't care about context
    /// (Slack, Telegram, Discord, ...) inherit the default impl which
    /// returns [`Self::conversation_unit`].  Zulip overrides to return
    /// [`ConversationUnit::BoundedThread`] when the inbound is in a
    /// topic and [`ConversationUnit::SlidingWindow`] when the inbound
    /// is a DM or a stream message without a topic.
    fn conversation_unit_for(&self, _ctx: Option<&ContextRef>) -> ConversationUnit {
        self.conversation_unit()
    }

    /// Outbound body format.  The dispatcher renders the agent's
    /// canonical Markdown into this before [`Self::send`].
    fn body_format(&self) -> BodyFormat;

    /// Mention / addressing detection strategy.
    fn mention_resolution(&self) -> MentionResolution;

    /// Installation auth model.
    fn auth_model(&self) -> InstallationAuthModel;

    /// Webhook signature scheme.
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme;

    /// Bot handle (`@AgentHarborBot` becomes `"AgentHarborBot"`).
    fn bot_handle(&self) -> &str;

    /// Recommended inbound transport on a fresh install.
    fn recommended_inbound_transport(&self) -> InboundTransport;

    /// What attention model this network supports.
    fn attention_capability(&self) -> AttentionCapability;

    /// Render the per-user onboarding strategy.  For Telegram this is a
    /// deep link built from the bot handle + JWT.
    fn user_onboarding(&self, install: &OrgInstall, jwt: &str) -> OnboardingStrategy;

    /// Public URL that opens an existing private chat with the bot.
    /// Telegram: `t.me/<bot>`.
    fn open_user_chat_url(&self, install: &OrgInstall) -> String;

    /// Public URL that opens an existing group chat when the network
    /// supports stable per-room URLs.  Returns `None` when the network
    /// has no such concept (e.g. Telegram private supergroups by id
    /// alone).  Default: `None`.
    fn open_room_chat_url(&self, _install: &OrgInstall, _platform_chat_id: &str) -> Option<String> {
        None
    }

    /// Parse an inbound payload into the network-agnostic shape.
    /// Default: `None` — adapters that wire this in M7+ override.
    fn parse_inbound(&self, _raw: &serde_json::Value) -> Option<InboundMessage> {
        None
    }

    /// Idempotency-key extractor from inbound webhook headers.
    /// Default: `None`.
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        None
    }

    /// Acknowledge an invocation.
    ///
    /// Adapters whose network exposes an "ack within N seconds" SLA
    /// (Linear's 10-second `thought` deadline; future MS Teams typing
    /// indicator) override this method to post the ack and return the
    /// platform-side session id for subsequent calls to reference.
    ///
    /// The default no-op returns `Ok(None)` so adapters without such an
    /// SLA (Slack, GitHub, GitLab, Telegram) don't need to opt out
    /// explicitly.
    fn acknowledge_invocation<'a>(
        &'a self,
        _install: &'a OrgInstall,
        _inbound: &'a InboundMessage,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Option<String>, ChatError>> + Send + 'a>,
    > {
        Box::pin(async { Ok(None) })
    }
}
