// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AMPA Adapter Manifest parser.
//!
//! The Agent Messaging and Presence Adapter (AMPA) protocol defines a
//! JSON-document manifest (`ampa-manifest/v1` or `ampa-manifest/v1.1`)
//! that every external adapter ships alongside its binary.  The host
//! reads the manifest at boot to:
//!
//! 1. Locate and launch the adapter binary.
//! 2. Negotiate capability defaults before the live handshake.
//! 3. Render the install-time form for tenant admins.
//! 4. Discover the adapter's custom agentic tools.
//! 5. Pick a sandbox / process-lifecycle policy.
//!
//! This crate parses both the **v1** schema (as documented in the
//! AMPA spec §8.1) and the additive **v1.1** capability fields
//! documented in §7.1 + §8.5.  v1 manifests round-trip with the
//! v1.1 capability fields filled in at their documented defaults
//! (`adapter_class = api_native`, all `requires_*` and
//! `may_request_human_attention` = `false`,
//! `session_persistence = tokens_in_install`,
//! `expected_volume = moderate_support`, `terms_of_service_url`
//! absent).  This matches the spec's "Hosts that do not understand
//! them treat them as defaults" forward-compatibility guarantee.
//!
//! # Parsing policy for unknown capability fields
//!
//! Per AMPA §7 ("New capability values are added by minor protocol
//! revisions. Adapters declaring an enum value the host does not
//! recognize cause the host to log a warning and proceed treating
//! the value as the namespace's default"), this crate **preserves
//! unknown capability fields** in [`AdapterCapabilities::extras`]
//! (a `serde_json::Map`).  This is forward-compatible by construction:
//! a v1.2 manifest with a new capability field round-trips through
//! v1.1 parsers without loss, and operators can inspect the captured
//! extras for diagnostics.  Strict-mode parsing (reject unknown
//! fields) is intentionally not offered — the spec says "log a
//! warning and proceed", and this is what
//! [`AdapterManifest::parse_json_str`] does (see [`ParseWarning`]).
//!
//! See the in-tree spec at
//! `specs/Public/Agent-Messaging-and-Presence-Adapters.md` for the
//! authoritative schema.

#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use ah_domain_types::RequiredFeature;

/// Re-exported alias for [`ah_domain_types::AttributeConstraint`].
///
/// Adapter authors building manifests programmatically (test
/// fixtures, host-side defaults) can import the wire type from this
/// crate without adding an explicit `ah-domain-types` dep.
pub type AttributeConstraintWire = ah_domain_types::AttributeConstraint;

// ---------------------------------------------------------------------
// Schema versioning
// ---------------------------------------------------------------------

/// Recognized `schema_version` values for the AMPA manifest.
///
/// The string forms (`"ampa-manifest/v1"`, `"ampa-manifest/v1.1"`) are
/// what appears on the wire; this enum is what the parser produces
/// after validation.  Any other string is rejected with
/// [`ManifestParseError::UnsupportedSchemaVersion`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SchemaVersion {
    /// `ampa-manifest/v1` — the v1 schema documented in §8.1.  v1.1
    /// capability additions parse with their documented defaults.
    #[serde(rename = "ampa-manifest/v1")]
    V1,
    /// `ampa-manifest/v1.1` — adds `adapter_class`,
    /// `required_executor_features`, `requires_browser_profile`,
    /// `requires_desktop_session`, `requires_human_bootstrap`,
    /// `may_request_human_attention`, `session_persistence`,
    /// `expected_volume`, `terms_of_service_url`.
    #[serde(rename = "ampa-manifest/v1.1")]
    V1_1,
}

impl SchemaVersion {
    /// The wire string for this schema version.
    pub fn as_str(self) -> &'static str {
        match self {
            SchemaVersion::V1 => "ampa-manifest/v1",
            SchemaVersion::V1_1 => "ampa-manifest/v1.1",
        }
    }
}

// ---------------------------------------------------------------------
// Adapter class (§7.1, §7.2)
// ---------------------------------------------------------------------

/// The high-level mode the adapter uses to reach the network.
///
/// Defaults to [`AdapterClass::ApiNative`] when absent (v1 manifests).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterClass {
    /// The adapter speaks the network's official API (Bot API, REST,
    /// WebSocket gateway, IMAP/SMTP).  No browser or desktop session
    /// required.  Default for all v1 reference adapters.
    #[default]
    ApiNative,
    /// The adapter drives a real client UI as if it were a human —
    /// `ah browser` for web clients (Mastodon, Bluesky, etc.) or
    /// `ah desktop` for native clients (iMessage on macOS, Signal
    /// Desktop, etc.).  Requires the host to render a compliance
    /// prompt referencing
    /// [`AdapterCapabilities::terms_of_service_url`], default to a
    /// VM-class sandbox, and bind the install to a specific
    /// `agent_browser_profile_id` or `desktop_session_id`.
    UiAutomation,
}

// ---------------------------------------------------------------------
// Session persistence + expected volume (§7.1)
// ---------------------------------------------------------------------

/// How the adapter keeps a logged-in session between AMPA sessions.
///
/// Defaults to [`SessionPersistence::TokensInInstall`] for `api_native`
/// adapters.  UI-automation adapters typically declare
/// [`SessionPersistence::CookiesInProfile`] (the bound
/// `agent_browser_profile_id` holds cookies + localStorage between
/// runs) or
/// [`SessionPersistence::PasswordstoreWithUnlock`] (the install holds a
/// reference into the host's password store; the operator unlocks per
/// session start).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPersistence {
    /// Tokens are stored directly in the encrypted `install_metadata`
    /// blob (OAuth refresh tokens, bot tokens, IMAP/SMTP creds).
    /// Default for v1 manifests.
    #[default]
    TokensInInstall,
    /// Browser cookies + localStorage are persisted in the bound
    /// `agent_browser_profile_id`.  The adapter relies on the browser
    /// profile staying intact between sessions; profile rotation
    /// requires re-bootstrap.
    CookiesInProfile,
    /// The host's password store holds the credential; the operator
    /// unlocks (e.g. provides a passphrase or biometric) at session
    /// start.  Used by UI-automation adapters whose target platforms
    /// disallow durable browser sessions.
    PasswordstoreWithUnlock,
}

/// Sizing hint for placement and rate-limit defaults.
///
/// Defaults to [`ExpectedVolume::ModerateSupport`] (the v1 reference
/// adapters' implicit working point — a few replies per minute, multiple
/// concurrent rooms).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedVolume {
    /// Low-volume marketing / outreach adapter.  Sub-minute pacing
    /// between sends; rate-limit defaults adjusted downward.  Typical
    /// for UI-automation adapters targeting platforms with tight
    /// anti-spam thresholds.
    LowMarketing,
    /// Default working point — moderate inbound volume, multiple
    /// concurrent threads, human-interactive cadence.
    #[default]
    ModerateSupport,
    /// High-throughput firehose adapter (large enterprise mailboxes,
    /// real-time market-data feeds, etc.).  Placement should prefer
    /// executors with reserved capacity; rate-limit defaults loosened.
    HighThroughput,
}

// ---------------------------------------------------------------------
// AdapterCapabilities (§7 + §7.1)
// ---------------------------------------------------------------------

/// The full capability descriptor block from a manifest's
/// `capabilities` field.
///
/// The v1 fields mirror the in-tree `ConversationalChannel` trait
/// metadata accessors (`channel_type`, `conversation_unit`,
/// `body_format`, etc.).  v1.1 adds the `adapter_class` namespace +
/// the `requires_*` + `may_request_human_attention` booleans + the
/// `session_persistence` / `expected_volume` / `terms_of_service_url`
/// hints.  All v1.1 fields are `#[serde(default)]`, so a v1 manifest
/// round-trips with documented defaults.
///
/// Unknown / future capability fields are preserved in [`Self::extras`]
/// so a v1.1 parser does not silently drop a v1.2 field.  Hosts that
/// inspect [`Self::extras`] can warn the operator that the manifest
/// declares fields they don't understand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdapterCapabilities {
    // -----------------------------------------------------------------
    // v1 capability fields (§7)
    // -----------------------------------------------------------------
    /// Network identifier (`"slack"`, `"telegram"`, `"github"`, ...).
    ///
    /// `channel_type` is permitted on both the top-level manifest and
    /// here in `capabilities` for forward-compatibility with the
    /// `init/initialize` handshake's capability echo.  The parser
    /// canonicalizes by storing the top-level value; the in-capabilities
    /// echo (when present) is consumed by `extras`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_type: Option<String>,

    /// Sliding-window vs. bounded-thread conversation model (or
    /// `hybrid` for adapters that resolve per-context).
    ///
    /// Serialized as a `snake_case` string (`"sliding_window"`,
    /// `"bounded_thread"`, `"hybrid"`).
    pub conversation_unit: ConversationUnit,

    /// Outbound body format the dispatcher renders the agent's
    /// canonical reply into.
    pub body_format: BodyFormat,

    /// How the network identifies "this message is addressed to the
    /// bot".  Discriminated union — the wire form carries a
    /// `"kind"` tag.
    pub mention_resolution: MentionResolution,

    /// How the adapter authenticates to the network.  Discriminated
    /// union — the wire form carries a `"kind"` tag.
    pub auth_model: AuthModel,

    /// Inbound-webhook signature verification scheme.  Discriminated
    /// union — the wire form carries a `"kind"` tag.
    pub webhook_signature_scheme: WebhookSignatureScheme,

    /// Default inbound transport when the adapter supports multiple.
    pub recommended_inbound_transport: InboundTransport,

    /// Coarse "what the bot can see in the room" capability.
    pub attention_capability: AttentionCapability,

    /// Threading model the network exposes.
    pub supports_threading: ThreadingSupport,

    /// Whether the adapter supports inbound + outbound attachments.
    #[serde(default)]
    pub supports_attachments: bool,

    /// Forward-looking voice support flag.
    #[serde(default)]
    pub supports_voice: bool,

    /// Optional header carrying the network's delivery id (used for
    /// idempotency).  `None` when the network's id sits inside the
    /// payload body (e.g. Email `Message-ID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id_header: Option<String>,

    // -----------------------------------------------------------------
    // v1.1 capability additions (§7.1)
    // -----------------------------------------------------------------
    /// `api_native` (default) vs. `ui_automation`.  Hosts treat absent
    /// values as `api_native`.
    #[serde(default)]
    pub adapter_class: AdapterClass,

    /// Executor features the host's scheduler must match when placing
    /// a session for this adapter.  The schema follows
    /// `ah_domain_types::RequiredFeature` (Executor-Enrollment §6.8).
    #[serde(default)]
    pub required_executor_features: Vec<RequiredFeature>,

    /// `true` when the adapter drives `ah browser` and the install
    /// MUST be bound to an `agent_browser_profile_id`.
    #[serde(default)]
    pub requires_browser_profile: bool,

    /// `true` when the adapter drives `ah desktop` and the install
    /// MUST be bound to a `desktop_session_id`.
    #[serde(default)]
    pub requires_desktop_session: bool,

    /// `true` when the adapter's first session needs a one-time
    /// interactive human login (UI-automation accounts, mailbox
    /// account creation).
    #[serde(default)]
    pub requires_human_bootstrap: bool,

    /// `true` when the adapter MAY emit `inbound/human_attention`
    /// notifications (login expired, CAPTCHA, 2FA, ToS prompt).
    /// Adapters that set this to `false` MUST NOT send the
    /// notification; the host's notification router treats stray
    /// emissions as a protocol error.
    #[serde(default)]
    pub may_request_human_attention: bool,

    /// How a logged-in session is persisted across AMPA sessions.
    /// Defaults to [`SessionPersistence::TokensInInstall`].
    #[serde(default)]
    pub session_persistence: SessionPersistence,

    /// Sizing hint used by the scheduler's placement algorithm and the
    /// host's rate-limit defaults.  Defaults to
    /// [`ExpectedVolume::ModerateSupport`].
    #[serde(default)]
    pub expected_volume: ExpectedVolume,

    /// URL to the platform's Terms of Service.  Required by the spec
    /// for `ui_automation` adapters — the host renders a compliance
    /// prompt referencing this URL at install time and gates further
    /// flow on explicit operator acknowledgement.  `None` for
    /// `api_native` adapters that need no ToS prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terms_of_service_url: Option<String>,

    // -----------------------------------------------------------------
    // Forward-compat: unknown fields preserved as-is.
    // -----------------------------------------------------------------
    /// Capability fields the parser did not recognize.  Preserved so
    /// a v1.1 host can round-trip a v1.2 manifest (and so a v1.2
    /// host loaded by an embedded v1.1 binary does not silently drop
    /// a future capability).  See the crate-level docs for the
    /// "warn + preserve" policy this crate implements.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: serde_json::Map<String, serde_json::Value>,
}

// ---------------------------------------------------------------------
// v1 capability enums (wire-shape — distinct from the in-tree
// ConversationalChannel trait enums to keep the parser independent of
// ah-bot-manager's heavyweight dep graph).
// ---------------------------------------------------------------------

/// Wire-format `conversation_unit` enum.
///
/// `Hybrid` is the v1 forward-compat lever: it instructs the host that
/// the adapter additionally implements `init/conversation_unit_for_context`
/// to resolve the unit per inbound (Zulip stream-vs-topic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationUnit {
    /// Recent messages form a sliding window.
    SlidingWindow,
    /// A discrete container (issue, PR, page).
    BoundedThread,
    /// Resolved per-context via `init/conversation_unit_for_context`.
    Hybrid,
}

/// Wire-format `body_format` enum (lists every v1 dialect the §7 table
/// names).  Forward-compat note: an unknown wire value is rejected
/// here — the spec's "log a warning, treat as namespace default"
/// fallback applies to unknown _capability fields_, not to unknown
/// enum values within a recognized field.  Hosts may handle that case
/// by treating a `ManifestParseError` as a deferred warning, but the
/// parser does not silently coerce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyFormat {
    /// Plain text, no markup.
    PlainText,
    /// Generic Markdown (WhatsApp / Matrix client-side).
    Markdown,
    /// CommonMark / GitHub-flavoured Markdown.
    GfmMarkdown,
    /// Telegram MarkdownV2 dialect.
    MarkdownV2,
    /// Telegram-flavoured HTML.
    Html,
    /// Slack mrkdwn dialect.
    SlackMrkdwn,
    /// Slack Block Kit structured JSON.
    SlackBlockKit,
    /// Matrix `m.room.message` payload.
    MatrixMessage,
    /// Teams Adaptive Card payload.
    AdaptiveCard,
    /// Email multipart MIME (text/plain + text/html).
    EmailMultipart,
    /// WhatsApp message template (pre-approved templates only).
    WhatsappTemplate,
}

/// Wire-format `mention_resolution` enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MentionResolution {
    /// Network only delivers events addressed to the bot (Linear).
    Addressed,
    /// Network's payload carries an explicit mention/entity list
    /// the dispatcher inspects.
    EventDriven,
    /// Substring scan for the bot handle in the body.
    StringMatch {
        /// Bot handle as the platform renders it (no leading `@`).
        bot_handle: String,
    },
    /// Dotted JSON path inside the inbound envelope to compare
    /// against the bot's platform user id.
    StructuredField {
        /// Dotted path to the field carrying the bot id.
        field_path: String,
    },
}

/// Wire-format `auth_model` discriminated union.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthModel {
    /// Long-lived bot token (Telegram, Discord).
    BotToken,
    /// OAuth 2.0 install with refresh.
    OauthWithRefresh {
        /// Requested scopes.
        scopes: Vec<String>,
    },
    /// GitHub App-style: a single PEM signs JWTs that mint
    /// per-install access tokens.
    GithubAppLike {
        /// Filesystem path to the App's PEM.
        app_pem_path: String,
        /// Dotted JSON path inside `install_metadata` carrying the
        /// per-install id.
        installation_id_field: String,
    },
    /// Email mailbox (paired IMAP + SMTP credentials).
    EmailMailbox,
    /// Generic `(username, password)` pair (IRC SASL, Mastodon
    /// UI-automation).
    Credentials,
    /// Long-lived API key (Zulip bot account).
    ApiKey,
    /// Long-lived per-device access token (Matrix homeserver login).
    AccessToken,
}

/// Wire-format `webhook_signature_scheme` discriminated union.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WebhookSignatureScheme {
    /// No inbound webhook (IMAP-pull, gateway-WS, IRC).
    None,
    /// HMAC-SHA256 over the body with a shared secret in a header.
    HmacSha256 {
        /// HTTP header carrying the signature.
        header: String,
        /// Where the verification secret lives.
        secret_source: SecretSource,
    },
    /// Ed25519 signature in a header (Discord interactions).
    Ed25519 {
        /// HTTP header carrying the signature.
        header: String,
    },
    /// Shared-secret token-in-header (older Webhook conventions).
    SharedSecret {
        /// HTTP header carrying the token.
        header: String,
    },
}

/// Where the [`WebhookSignatureScheme::HmacSha256`] secret is sourced
/// from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum SecretSource {
    /// Per-install signing secret stored on the `chat_org_installs` row.
    OrgInstall,
    /// Per-row `webhook_secret` from the `channels` table.
    ChannelRow,
    /// Static, network-wide secret from server config.
    StaticConfig,
}

/// Wire-format `recommended_inbound_transport` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboundTransport {
    /// HTTPS webhook delivery.
    Webhook,
    /// Long-poll via the network's getUpdates-style API.
    LongPoll,
    /// Persistent WebSocket / gateway connection.
    GatewayWs,
    /// Long-lived IMAP IDLE per install.
    MailboxPoll,
    /// Long-lived TCP/TLS IRC connection.
    IrcGateway,
}

/// Wire-format `attention_capability` enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttentionCapability {
    /// Bot reads every message in the room.
    FullReadActOnMention,
    /// Bot only sees mentions; backfills history on invoke.
    MentionOnlyBackfillOnInvoke,
    /// Per-room policy resolved via a lookup call.
    PerRoom {
        /// Adapter method to call for the per-room lookup.
        lookup: String,
    },
}

/// Wire-format `supports_threading` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadingSupport {
    /// No threading.
    None,
    /// Flat replies (Slack thread_ts, GitHub comment-on-comment).
    FlatReplies,
    /// Bounded threads (issues, PRs).
    BoundedThreads,
    /// Topic-scoped threads (Zulip).
    TopicScoped,
}

// Forward-compat: callers that only need the v1.0 capability shape
// without depending on `ConversationalChannel` get the wire types
// directly from this module.

// ---------------------------------------------------------------------
// Other top-level manifest blocks
// ---------------------------------------------------------------------

/// Transport binding (§9) the adapter speaks.  The discriminator is the
/// `kind` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Transport {
    /// JSON-RPC 2.0 over stdio (REQUIRED v1 binding).
    StdioJsonRpc {
        /// `"newline_delimited"` or `"content_length"` (LSP-style).
        framing: String,
    },
    /// JSON-RPC 2.0 over WebSocket (RECOMMENDED for long-lived
    /// adapters).
    WebsocketJsonRpc {
        /// WebSocket URL the host connects to.
        url: String,
    },
    /// SSZ over WebSocket (OPTIONAL).
    SszWebsocket {
        /// WebSocket URL the host connects to.
        url: String,
    },
    /// gRPC over Unix Domain Socket (OPTIONAL).
    GrpcUds {
        /// Filesystem path to the socket.
        path: String,
    },
}

/// One install-form-schema field.  The host's WebUI renders these into
/// a form whose submission populates `chat_org_installs.install_metadata`
/// (secrets are envelope-encrypted before storage).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallFormField {
    /// Field name (also the key under `install_metadata` after submit).
    pub name: String,
    /// Human-facing label rendered in the form.
    pub label: String,
    /// Wire type:
    /// - `"string"` — free-text.
    /// - `"secret"` — masked input; encrypted before storage.
    /// - `"agent_browser_profile_ref"` — dropdown of existing
    ///   `agent_browser_profile_id` values (v1.1).
    /// - `"desktop_session_ref"` — dropdown of existing
    ///   `desktop_session_id` values (v1.1).
    #[serde(rename = "type")]
    pub field_type: String,
    /// Whether the field is required for submission.
    #[serde(default)]
    pub required: bool,
}

/// The `install_form_schema` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallFormSchema {
    /// Ordered list of form fields.
    pub fields: Vec<InstallFormField>,
}

/// One custom-tool declaration (§6.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomTool {
    /// Tool name.
    pub name: String,
    /// Namespace (e.g. `"slack"`) — the host prefixes invocations
    /// with this string to keep tools disambiguated across installs.
    pub namespace: String,
    /// Free-form human description surfaced to the agent's LLM.
    pub description: String,
    /// JSON Schema for the tool's input payload.
    pub input_schema: serde_json::Value,
    /// JSON Schema for the tool's output payload.
    pub output_schema: serde_json::Value,
}

/// Security profile (§10) the host enforces when launching the
/// adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityProfile {
    /// `"none"` | `"seccomp"` | `"landlock"` | `"wasmtime"` |
    /// `"vm_required"` (v1.1 for `ui_automation` adapters).
    pub sandbox: String,
    /// `"none"` | `"scratch_tmpdir"` | `"configured_paths"`.
    pub filesystem_access: String,
    /// `"outbound_only"` | `"none"`.
    pub network_access: String,
    /// Optional allowlist of syscalls when `sandbox = "seccomp"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub syscalls: Vec<String>,
}

/// Per-install vs. shared-session policy (§8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessLifecycle {
    /// `true` if the adapter wants one process per install.
    pub per_install_session: bool,
    /// Operator-facing cap; the host uses this as a placement hint.
    pub max_concurrent_sessions: u32,
    /// Respawn policy on adapter exit.
    pub respawn_policy: RespawnPolicy,
}

/// What to do when the adapter process exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RespawnPolicy {
    /// Always respawn (clean exit or crash).
    OnExit,
    /// Only respawn on non-zero exit / signal.
    OnCrash,
    /// Never respawn — the host treats exit as terminal.
    Never,
}

// ---------------------------------------------------------------------
// Manifest envelope
// ---------------------------------------------------------------------

/// One parsed AMPA adapter manifest.
///
/// Top-level fields mirror the JSON shape documented in AMPA §8.1.
/// The v1.1 spec did not add or rename any top-level field — all v1.1
/// additions live inside [`Self::capabilities`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdapterManifest {
    /// `"ampa-manifest/v1"` or `"ampa-manifest/v1.1"`.
    pub schema_version: SchemaVersion,
    /// Adapter binary name (e.g. `"ah-adapter-slack"`).
    pub name: String,
    /// Network identifier (`"slack"`, `"telegram"`, `"github"`, ...).
    pub channel_type: String,
    /// Adapter semver string.
    pub version: String,
    /// Protocol versions the adapter speaks at the AMPA level.
    /// The wire form is an array of numbers (`[1]`, `[1, 1.1]`); the
    /// parser preserves the raw `serde_json::Number` values so a
    /// future minor (e.g. `1.2`) round-trips without loss.
    pub protocol_versions: Vec<serde_json::Number>,
    /// Filesystem path to the adapter binary.
    pub binary: String,
    /// Args to launch the binary with.
    #[serde(default)]
    pub args: Vec<String>,
    /// Transport binding declaration.
    pub transport: Transport,
    /// Capability descriptor block.
    pub capabilities: AdapterCapabilities,
    /// Form schema the WebUI renders for tenant admins.
    pub install_form_schema: InstallFormSchema,
    /// Custom agentic tools (§6).
    #[serde(default)]
    pub custom_tools: Vec<CustomTool>,
    /// Common-tools the adapter opts into (`"search_messages"`,
    /// `"user_lookup"`, `"recent_history"`, `"room_member_list"`).
    #[serde(default)]
    pub common_tools_opt_in: Vec<String>,
    /// Security profile.
    pub security: SecurityProfile,
    /// Per-install vs. shared-session policy.
    pub process_lifecycle: ProcessLifecycle,
    /// Minimum host version the adapter requires.
    pub minimum_host_version: String,
    /// Forward-compat: top-level fields the parser did not recognize.
    /// Preserved so a v1.1 host can round-trip a v1.2 manifest.
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extras: serde_json::Map<String, serde_json::Value>,
}

// ---------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------

/// One warning emitted during parsing.  Returned alongside the parsed
/// manifest so callers can surface them in the operator UI without
/// failing the load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseWarning {
    /// One or more capability fields were not recognized; they were
    /// preserved in [`AdapterCapabilities::extras`].
    UnknownCapabilityFields(Vec<String>),
    /// One or more top-level manifest fields were not recognized;
    /// they were preserved in [`AdapterManifest::extras`].
    UnknownTopLevelFields(Vec<String>),
    /// `ui_automation` adapter missing the `terms_of_service_url`
    /// required by §7.2.  The parser does not fail — the spec's
    /// validation responsibility sits with the install-time UI — but
    /// the host logs a warning so operators can flag the manifest.
    UiAutomationMissingTos,
    /// `ui_automation` adapter declared `requires_browser_profile =
    /// false` AND `requires_desktop_session = false`.  By definition
    /// a UI-automation adapter drives one or the other; this is
    /// almost certainly a manifest authoring mistake.
    UiAutomationWithoutBindingRequirement,
}

/// All errors the parser can produce.
#[derive(Debug, Error)]
pub enum ManifestParseError {
    /// Invalid JSON syntax.
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// `schema_version` is not one of the recognized values.
    #[error(
        "unsupported schema_version: expected ampa-manifest/v1 or ampa-manifest/v1.1, got {0:?}"
    )]
    UnsupportedSchemaVersion(String),
    /// IO error reading a manifest file from disk.
    #[error("IO error reading manifest {path}: {source}")]
    Io {
        /// Path to the manifest file that failed to load.
        path: String,
        /// Underlying IO error.
        #[source]
        source: std::io::Error,
    },
}

impl AdapterManifest {
    /// Parse a manifest from a JSON string.
    ///
    /// Returns the parsed manifest + any [`ParseWarning`]s emitted
    /// during the parse.  Unknown capability fields are preserved in
    /// [`AdapterCapabilities::extras`] and reported via
    /// [`ParseWarning::UnknownCapabilityFields`].  Unknown top-level
    /// fields go to [`Self::extras`] and
    /// [`ParseWarning::UnknownTopLevelFields`].
    pub fn parse_json_str(s: &str) -> Result<(Self, Vec<ParseWarning>), ManifestParseError> {
        // Pre-parse pass: validate the schema_version string.  We
        // intentionally do this before serde_json::from_str so we can
        // produce a structured error pointing at the offending value
        // rather than letting serde report it as a generic enum error.
        let raw: serde_json::Value = serde_json::from_str(s)?;
        if let Some(sv) = raw.get("schema_version").and_then(|v| v.as_str()) {
            if sv != "ampa-manifest/v1" && sv != "ampa-manifest/v1.1" {
                return Err(ManifestParseError::UnsupportedSchemaVersion(sv.to_string()));
            }
        }

        let manifest: AdapterManifest = serde_json::from_value(raw)?;
        let warnings = collect_warnings(&manifest);
        for w in &warnings {
            match w {
                ParseWarning::UnknownCapabilityFields(names) => {
                    tracing::warn!(
                        unknown_fields = ?names,
                        "AMPA manifest contains unknown capability fields; preserved as extras"
                    );
                }
                ParseWarning::UnknownTopLevelFields(names) => {
                    tracing::warn!(
                        unknown_fields = ?names,
                        "AMPA manifest contains unknown top-level fields; preserved as extras"
                    );
                }
                ParseWarning::UiAutomationMissingTos => {
                    tracing::warn!(
                        "AMPA manifest with adapter_class=ui_automation is missing terms_of_service_url \
                         (host install UI MUST gate flow on operator ack of platform ToS)"
                    );
                }
                ParseWarning::UiAutomationWithoutBindingRequirement => {
                    tracing::warn!(
                        "AMPA manifest with adapter_class=ui_automation declares neither \
                         requires_browser_profile nor requires_desktop_session; this is almost \
                         certainly an authoring mistake"
                    );
                }
            }
        }
        Ok((manifest, warnings))
    }

    /// Convenience constructor that loads + parses a manifest from a
    /// filesystem path.
    pub fn from_path(
        path: impl AsRef<std::path::Path>,
    ) -> Result<(Self, Vec<ParseWarning>), ManifestParseError> {
        let path = path.as_ref();
        let s = std::fs::read_to_string(path).map_err(|e| ManifestParseError::Io {
            path: path.display().to_string(),
            source: e,
        })?;
        Self::parse_json_str(&s)
    }
}

fn collect_warnings(manifest: &AdapterManifest) -> Vec<ParseWarning> {
    let mut warnings = Vec::new();
    if !manifest.capabilities.extras.is_empty() {
        let mut names: Vec<String> = manifest.capabilities.extras.keys().cloned().collect();
        names.sort();
        warnings.push(ParseWarning::UnknownCapabilityFields(names));
    }
    if !manifest.extras.is_empty() {
        let mut names: Vec<String> = manifest.extras.keys().cloned().collect();
        names.sort();
        warnings.push(ParseWarning::UnknownTopLevelFields(names));
    }
    if manifest.capabilities.adapter_class == AdapterClass::UiAutomation {
        if manifest.capabilities.terms_of_service_url.is_none() {
            warnings.push(ParseWarning::UiAutomationMissingTos);
        }
        if !manifest.capabilities.requires_browser_profile
            && !manifest.capabilities.requires_desktop_session
        {
            warnings.push(ParseWarning::UiAutomationWithoutBindingRequirement);
        }
    }
    warnings
}

// ---------------------------------------------------------------------
// Convenience helpers used by the placement matcher (Phase E.2 will
// consume this surface).
// ---------------------------------------------------------------------

impl AdapterCapabilities {
    /// Returns `true` if the adapter has any executor-feature
    /// constraints the placement matcher needs to evaluate.  Phase
    /// E.2 wires this into `ExecutorPlacementMatcher`; surfaced here
    /// so callers can short-circuit when the constraint set is empty
    /// (the v1-default case).
    pub fn has_executor_constraints(&self) -> bool {
        !self.required_executor_features.is_empty()
    }

    /// Returns `true` if the host MUST bind this install to either an
    /// `agent_browser_profile_id` or a `desktop_session_id`.
    pub fn requires_install_binding(&self) -> bool {
        self.requires_browser_profile || self.requires_desktop_session
    }

    /// Returns `true` if the adapter is a `ui_automation` class
    /// (convenience wrapper around the [`AdapterClass`] check).
    pub fn is_ui_automation(&self) -> bool {
        matches!(self.adapter_class, AdapterClass::UiAutomation)
    }
}

// ---------------------------------------------------------------------
// Re-exports used by Phase E.2/E.3/E.4.
// ---------------------------------------------------------------------

/// Re-exported for downstream callers that build manifests
/// programmatically (test fixtures, host-side defaults).  See
/// [`ah_domain_types::executor_features`] for the canonical
/// catalog.
pub use ah_domain_types::executor_features as required_feature_catalog;

// Sorted list of v1.1 capability field names the parser recognizes.
// Used by tests + by the documentation generator to enumerate the
// addition set without re-reading the spec.
pub(crate) const V1_1_CAPABILITY_FIELD_NAMES: &[&str] = &[
    "adapter_class",
    "expected_volume",
    "may_request_human_attention",
    "required_executor_features",
    "requires_browser_profile",
    "requires_desktop_session",
    "requires_human_bootstrap",
    "session_persistence",
    "terms_of_service_url",
];

/// Returns the names of the v1.1 capability fields, sorted.  Used by
/// downstream tooling that enumerates the v1.1 addition set without
/// re-reading the spec.
pub fn v1_1_capability_field_names() -> &'static [&'static str] {
    V1_1_CAPABILITY_FIELD_NAMES
}

// ---------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_version_round_trips() {
        let v1 = SchemaVersion::V1;
        let v1_1 = SchemaVersion::V1_1;
        assert_eq!(v1.as_str(), "ampa-manifest/v1");
        assert_eq!(v1_1.as_str(), "ampa-manifest/v1.1");
        let s = serde_json::to_string(&v1).unwrap();
        assert_eq!(s, "\"ampa-manifest/v1\"");
        let s = serde_json::to_string(&v1_1).unwrap();
        assert_eq!(s, "\"ampa-manifest/v1.1\"");
        let back: SchemaVersion = serde_json::from_str("\"ampa-manifest/v1\"").unwrap();
        assert_eq!(back, SchemaVersion::V1);
        let back: SchemaVersion = serde_json::from_str("\"ampa-manifest/v1.1\"").unwrap();
        assert_eq!(back, SchemaVersion::V1_1);
    }

    #[test]
    fn adapter_class_default_is_api_native() {
        // Spec §7.1: "Hosts that do not understand them treat them as
        // defaults (adapter_class = api_native, requires_* = false,
        // may_request_human_attention = false)."
        let default: AdapterClass = Default::default();
        assert_eq!(default, AdapterClass::ApiNative);
    }

    #[test]
    fn session_persistence_default_is_tokens_in_install() {
        let d: SessionPersistence = Default::default();
        assert_eq!(d, SessionPersistence::TokensInInstall);
    }

    #[test]
    fn expected_volume_default_is_moderate_support() {
        let d: ExpectedVolume = Default::default();
        assert_eq!(d, ExpectedVolume::ModerateSupport);
    }

    #[test]
    fn v1_1_capability_field_names_are_sorted_and_unique() {
        let names = v1_1_capability_field_names();
        let mut sorted: Vec<&&str> = names.iter().collect();
        sorted.sort();
        let sorted_strs: Vec<&&str> = sorted.into_iter().collect();
        let original_strs: Vec<&&str> = names.iter().collect();
        assert_eq!(sorted_strs, original_strs, "field names must be sorted");

        let unique: std::collections::BTreeSet<&&str> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "field names must be unique");
    }

    #[test]
    fn unsupported_schema_version_is_rejected() {
        // Use serde_json::Value to build a manifest with bogus version.
        let s = r#"{"schema_version":"ampa-manifest/v2.0","name":"x","channel_type":"x","version":"1.0.0","protocol_versions":[1],"binary":"/x","transport":{"kind":"stdio_json_rpc","framing":"newline_delimited"},"capabilities":{"conversation_unit":"sliding_window","body_format":"plain_text","mention_resolution":{"kind":"addressed"},"auth_model":{"kind":"bot_token"},"webhook_signature_scheme":{"kind":"none"},"recommended_inbound_transport":"webhook","attention_capability":{"kind":"full_read_act_on_mention"},"supports_threading":"none"},"install_form_schema":{"fields":[]},"security":{"sandbox":"none","filesystem_access":"none","network_access":"none"},"process_lifecycle":{"per_install_session":true,"max_concurrent_sessions":1,"respawn_policy":"on_crash"},"minimum_host_version":"0.0.0"}"#;
        let err = AdapterManifest::parse_json_str(s).unwrap_err();
        assert!(
            matches!(err, ManifestParseError::UnsupportedSchemaVersion(v) if v == "ampa-manifest/v2.0")
        );
    }
}
