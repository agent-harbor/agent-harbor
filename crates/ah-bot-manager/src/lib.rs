// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-tenant bot/channel manager for Agent Harbor.
//!
//! This crate is the M1 deliverable of the Telegram-Chat initiative.  It
//! replaces the single-workspace `.ah/channels.toml` filesystem registry
//! with a tenant-scoped, DB-backed registry whose tokens never live on disk
//! in plaintext.
//!
//! # Architecture
//!
//! - [`TokenCipher`]: AES-256-GCM helper.  Wraps and unwraps short payloads
//!   under a 32-byte master key loaded from a file path declared on
//!   `ServerConfig::token_encryption_key_path`.  Functions as the server's
//!   **K**ey **E**ncryption **K**ey in the envelope-encryption design.
//!
//! - [`TenantDataKeyManager`]: envelope encryption.  Each tenant gets its
//!   own **D**ata **E**ncryption **K**ey (DEK) wrapped under the server
//!   master KEK and persisted in `tenant_data_keys`.  Per-channel tokens
//!   are encrypted under the tenant DEK and persisted in `channel_secrets`.
//!
//! - [`ChannelStore`] trait + [`DbChannelStore`] impl: tenant-scoped CRUD
//!   over the `channels` table.  `list`/`get` return masked tokens; only
//!   the privileged [`ChannelStore::reveal_token`] decrypts (used solely by
//!   the per-bot worker at startup).
//!
//! M2 builds on top of these primitives: the deep-link onboarding flow
//! stores its platform bot row in `channels` with `purpose = 'platform'`
//! and uses the same envelope-encryption surface to persist team-branded
//! tokens once those land in M5.

#![deny(rust_2018_idioms)]
#![warn(missing_docs)]

pub mod adapters;
pub mod bindings;
pub mod cipher;
pub mod conversational_channel;
pub mod data_keys;
pub mod error;
pub mod forge_write;
pub mod notifier;
pub mod org_installs;
pub mod platform_token;
pub mod project_bindings;
pub mod rbac;
pub mod room_bindings;
mod sqlite_writer;
pub mod start_token;
pub mod store;
pub mod supervisor;
pub mod telegram_api;
pub mod webhook_deliveries;

pub use bindings::{ChatBindingError, ChatBindingStore, ChatUserBinding, DbJtiSeenSet};
pub use cipher::{TokenCipher, WrappedSecret};
pub use conversational_channel::{
    AttentionCapability, BodyFormat, BoundedThread, ChatError, ChatSearchQuery, ContextRef,
    ConversationUnit, ConversationalChannel, HeaderMap, InboundMessage as ChatInboundMessage,
    InboundTransport, InstallationAuthModel, MentionResolution, OnboardingStrategy, OrgInstall,
    OutboundMessage as ChatOutboundMessage, SecretSource, ThreadRef, WebhookSignatureScheme,
};
pub use data_keys::TenantDataKeyManager;
pub use error::{BotManagerError, BotManagerResult};
pub use notifier::{ChannelChangeEvent, ChannelChangeNotifier, LocalBroadcast, PostgresListen};
pub use platform_token::{PlatformTokenError, PlatformTokenSource};
pub use rbac::{ChatRbacError, ChatRbacStore, NewRbacMapping, RbacMapping};
pub use room_bindings::{
    ChatRoomBinding, ChatRoomBindingError, ChatRoomBindingStore,
    ListFilter as ChatRoomBindingListFilter,
};
pub use start_token::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_ROOM_BIND_SCOPE, CHAT_USER_BIND_SCOPE, InMemoryJtiSeenSet,
    JtiSeenSet, StartTokenClaims, StartTokenError, StartTokenKey, StartTokenSigner, fresh_jti,
};
pub use store::{
    ChannelRecord, ChannelStats, ChannelStore, ChannelStoreError, ChannelUpdate,
    CreateChannelParams, DbChannelStore, MaskedChannel, SupervisorChannelRow,
};
pub use supervisor::{
    BackstopPoller, BotSupervisor, BotSupervisorHandle, BotWorkerFactory,
    DEFAULT_BACKSTOP_INTERVAL, WebhookInboxRegistry, start_with_local_broadcast,
};
pub use telegram_api::{
    BotIdentity, Chat, ChatAdministratorRights, ChatMember, Message, MessageEntity,
    MockTelegramApiClient, RealTelegramApiClient, SendMessage, TelegramApiClient, TelegramApiError,
    Update, User, WebhookInfo,
};

pub use adapters::email::DkimVerification as EmailDkimVerification;
pub use adapters::email::{
    BounceInfo as EmailBounceInfo, BounceKind as EmailBounceKind, DkimResult as EmailDkimResult,
    DmarcAction, DmarcAlignment, DmarcOverride, DmarcPolicy, DmarcVerdict, EMAIL_CHANNEL_TYPE,
    EmailApiClient, EmailError, EmailInboxStream, InboundMailAuthenticator, InboundMessageUid,
    MailAuthError, MailAuthVerdict, MailAuthentication, MailgunVerifier, MailpitHttpEmailApiClient,
    OutboundEmail, ParsedCommand as EmailParsedCommand, ParsedEmail as ParsedEmailMessage,
    ParsedEmailEvent, PostmarkAuth, RawEmail, RealEmailApiClient, RelayParseError, RelayProvider,
    SendgridVerifier, SpfRecord, SpfResult, StaticDkimResolver, UnauthenticatedReason,
    evaluate_dmarc_verdict, parse_bounce as parse_email_bounce,
    parse_command as parse_email_command, parse_dmarc_record, parse_mailgun_form,
    parse_postmark_json, parse_sendgrid_form, resolve_dmarc_policy,
};
pub use adapters::github::{
    DEFAULT_FORGE_REQUEST_TIMEOUT, DEFAULT_PER_INSTALL_CONCURRENCY, GITHUB_CHANNEL_TYPE,
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, GitHubApiClient,
    GitHubComment, GitHubError, GitHubForgeWriteClient, GitHubInstallationLimiter,
    GitHubInstallationMetadata, GitHubInstallationRepo, GitHubIssue, GitHubLimiterRegistry,
    GitHubPauseState, GitHubThreadKind, GitHubUser, InstallationToken, InstallationTokenCache,
    MockGitHubApiClient, ParsedGitHubEvent, PostDiscussionCommentCall, PostIssueCommentCall,
    PostPrReviewCommentCall, QueuedDelivery, RealGitHubApiClient,
};
pub use adapters::gitlab::{
    DEFAULT_GITLAB_BASE_URL, GITLAB_CHANNEL_TYPE, GITLAB_DELIVERY_HEADER,
    GITLAB_LEGACY_TOKEN_HEADER, GITLAB_SIGNATURE_HEADER, GitLabApiClient, GitLabDiscussion,
    GitLabError, GitLabGroup, GitLabIssuableKind, GitLabIssue, GitLabMergeRequest, GitLabNote,
    GitLabProject, GitLabProjectMember, GitLabRefreshedToken, GitLabThreadKind, GitLabUser,
    MockGitLabApiClient, ParsedGitLabEvent, PostNoteCall, RealGitLabApiClient,
};
pub use adapters::irc::{
    DEFAULT_IRC_FLOOD_BURST, DEFAULT_IRC_FLOOD_RATE_PER_SEC, IRC_CHANNEL_TYPE, IrcApiClient,
    IrcConnection, IrcError, IrcEvent, IrcFloodLimiter, IrcMessage, RealIrcApiClient,
    RealIrcConnection, TokenBucket, build_sasl_plain_payload,
};
pub use adapters::linear::{
    ALERT_CLEAR_THRESHOLD_PCT as LINEAR_ALERT_CLEAR_THRESHOLD_PCT,
    ALERT_THRESHOLD_PCT as LINEAR_ALERT_THRESHOLD_PCT,
    COMPLEXITY_USED_HEADER as LINEAR_COMPLEXITY_USED_HEADER, DEFAULT_LINEAR_BASE_URL,
    LINEAR_CHANNEL_TYPE, LINEAR_OAUTH_TOKEN_URL, LINEAR_SIGNATURE_HEADER, LinearApiClient,
    LinearCallRecord, LinearComment, LinearComplexityTracker, LinearError, LinearIssue,
    LinearRefreshedToken, LinearTeam, LinearThrottleQueue, LinearUser, LinearWorkspaceMembership,
    MockLinearApiClient, ParsedLinearEvent, QueuedLinearDelivery, RealLinearApiClient,
    THROTTLE_THRESHOLD_PCT as LINEAR_THROTTLE_THRESHOLD_PCT,
};
pub use adapters::matrix::{
    MATRIX_CHANNEL_TYPE, MatrixApiClient, MatrixError, MatrixLoginResponse, MatrixMember,
    MatrixSyncResponse, MatrixUserProfile, MentionScan as MatrixMentionScan, ParsedMatrixEvent,
    ParsedMatrixInvite, RealMatrixApiClient, detect_mention as detect_matrix_mention,
    parse_sync_response as parse_matrix_sync_response,
};
pub use adapters::slack::{
    MockSlackApiClient, MockSocketModeTransport, PostMessageCall, RealSlackApiClient,
    RealSocketModeTransport, SOCKET_MODE_ENVELOPE_ID_KEY, SlackApiClient, SlackAuthTest,
    SlackError, SlackMessage, SlackUser, SocketModeAck, SocketModeTransport,
};
pub use adapters::whatsapp::{
    BusinessProfile as WhatsAppBusinessProfile, DEFAULT_SESSION_WINDOW_SECS,
    DEFAULT_WHATSAPP_BASE_URL, InteractiveButton as WhatsAppInteractiveButton,
    InteractiveListRow as WhatsAppInteractiveListRow,
    InteractivePayload as WhatsAppInteractivePayload, MarkAsReadCall as WhatsAppMarkAsReadCall,
    MockWhatsAppApiClient, ParsedWhatsAppEvent, QueuedWhatsAppDelivery, RealWhatsAppApiClient,
    SendInteractiveMessageCall as WhatsAppSendInteractiveMessageCall,
    SendTemplateMessageCall as WhatsAppSendTemplateMessageCall,
    SendTextMessageCall as WhatsAppSendTextMessageCall, SessionWindowTracker,
    TemplateParameter as WhatsAppTemplateParameter, UploadMediaCall as WhatsAppUploadMediaCall,
    WHATSAPP_CHANNEL_TYPE, WHATSAPP_SIGNATURE_HEADER, WhatsAppApiClient, WhatsAppError,
    WhatsAppMessageKind, WhatsAppRateLimitState, WhatsAppTemplate,
};
pub use adapters::zulip::{
    DEFAULT_ZULIP_BASE_URL, EventQueueRegistration as ZulipEventQueueRegistration,
    MockZulipApiClient, ParsedZulipChatKind, ParsedZulipEvent, RealZulipApiClient,
    SendDmMessageCall as ZulipSendDmMessageCall,
    SendStreamMessageCall as ZulipSendStreamMessageCall, ZULIP_CHANNEL_TYPE, ZulipApiClient,
    ZulipError, ZulipEvent, ZulipMessage, ZulipStream, ZulipTopic, ZulipUser,
};
pub use org_installs::{
    ChatOrgInstall, ChatOrgInstallError, ChatOrgInstallStore, CreateOrgInstallParams, WebhookHealth,
};
pub use project_bindings::{
    ChatProjectBinding, ChatProjectBindingError, ChatProjectBindingStore,
    CreateProjectBindingParams,
};
pub use webhook_deliveries::{
    ChatWebhookDeliveryError, ChatWebhookDeliveryStore, ClaimToken, DeliveryClaim,
};
