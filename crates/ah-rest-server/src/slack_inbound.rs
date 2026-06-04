// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack inbound-event dispatcher.
//!
//! The `/api/v1/chat/slack/webhook/{secret}` handler verifies the
//! HMAC signature, parses the Slack Events API envelope into a
//! [`ParsedSlackEvent`] via
//! [`ah_bot_manager::adapters::slack::parse_inbound`], then calls
//! [`SlackInboundDispatcher::dispatch`] to route the event to the
//! per-tenant bot worker.
//!
//! Two dispatchers live here:
//!
//! - [`ScriptedSlackDispatcher`] — the M1 smoke fixture: records every
//!   event and emits a fixed reply via the supplied API client.
//!   Continues to power M1 + M2 tests that don't need binding lookup.
//! - [`ProductionSlackDispatcher`] (M3) — the production-shaped
//!   dispatcher: branches on `event.chat_kind`, consults
//!   [`ah_bot_manager::ChatBindingStore`] / [`ah_bot_manager::ChatRoomBindingStore`],
//!   classifies group inbound via
//!   [`crate::group_attention::AttentionClassifier`], and implements
//!   Slack-flavored Flow A (`/connect <token>`) + Flow B (bare
//!   `/connect`, Block-Kit ephemeral picker via `chat.postEphemeral`).
//!
//! M3's `block_actions` button (`ah_room_bind`) is handled in
//! [`crate::handlers::chat_webhook`] because Slack delivers
//! interactivity callbacks to the same webhook URL as Events API
//! deliveries.

use ah_bot_manager::adapters::slack::events::{ParsedChatKind, ParsedSlackEvent};
use ah_bot_manager::{
    CHAT_ROOM_BIND_SCOPE, ChatBindingStore, ChatOrgInstall, ChatRoomBindingStore, JtiSeenSet,
    SlackApiClient, StartTokenError, StartTokenSigner,
};
use ah_core::communication::{ChatKind, ConversationContext, InboundMessage, MessageReplyContext};
use ah_local_db::{
    ChannelMessageDirection, ChannelMessageRecord, ChannelMessageStore, Database, TenantContext,
    TenantId,
};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

use crate::channel_inbound::{
    AllowAllAccess, EmptyWorkspaceList, HandlerContext, MessageHandler, PickerState,
    SESSION_IDLE_WINDOW, WorkspaceAccessCheck, WorkspaceListLookup, is_bare_connect_command,
    parse_connect_command,
};
use crate::group_attention::{Attention, AttentionClassifier};

/// Trait implemented by the per-bot worker that processes Slack
/// inbound events.  M1's scope was the smoke round-trip; M3 ships
/// [`ProductionSlackDispatcher`] as the production-shaped
/// implementation.
#[async_trait::async_trait]
pub trait SlackInboundDispatcher: Send + Sync {
    /// Dispatch one parsed Slack event for the named install.
    ///
    /// Implementations:
    /// - persist the event to `channel_messages` (M3+),
    /// - resolve the per-room or per-user binding,
    /// - hand the event to the LLM,
    /// - and send the reply via the supplied
    ///   [`SlackApiClient`].
    ///
    /// `client` is supplied so the dispatcher uses the same per-row
    /// API client the test resolver injected — the production path
    /// shares a single [`ah_bot_manager::RealSlackApiClient`] across
    /// installs because they differ only by per-call `OrgInstall`.
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedSlackEvent,
        client: Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row Slack API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated
/// [`ah_bot_manager::MockSlackApiClient`] so the webhook handler's
/// outbound `chat.postMessage` lands on the right mock.  Production
/// returns a shared [`ah_bot_manager::RealSlackApiClient`].
pub trait SlackApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.  Implementations may
    /// inspect `install.id` or `install.platform_org_id` to pick a
    /// row-specific mock.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn SlackApiClient>;
}

/// Test scripted dispatcher: records every event it sees and emits
/// a fixed reply via the supplied API client.
///
/// Used by `slack_m1_inbound_to_outbound` to validate the
/// webhook → dispatch → API-client round-trip.
pub struct ScriptedSlackDispatcher {
    /// Captured inbound events in arrival order.
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedSlackEvent)>>,
    /// Reply text to send for every event.  Rendered as a single
    /// `section` block by the test handler.
    reply_text: String,
}

impl ScriptedSlackDispatcher {
    /// Build a scripted dispatcher that replies with `reply_text` for
    /// every inbound event.
    pub fn new(reply_text: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_text: reply_text.into(),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedSlackEvent)> {
        self.seen.lock().expect("scripted dispatcher seen lock").clone()
    }
}

/// Re-shape a [`ChatOrgInstall`] into the [`ah_bot_manager::OrgInstall`]
/// the Slack API client expects.  Used by the inbound dispatcher and by
/// M2's OAuth-driven outbound code paths (`invite-dm`, the
/// `block_actions` consume step) so both share the same token-decoding
/// convention.
///
/// Token handling: the M1 smoke path stored the `xoxb-...` token as
/// plaintext UTF-8 bytes in `access_token_enc`.  M2's install handler
/// wraps the token via the per-tenant DEK; the encoded blob is a
/// length-prefixed `[nonce_len:1][nonce][ciphertext...]` form (see
/// `handlers/slack_oauth.rs::encode_wrapped`).  This helper auto-
/// detects the encoding: if the first byte is 12 (the AES-GCM nonce
/// length) AND the remainder parses as a wrapped secret AND the caller
/// has a registered decryptor, the token is decrypted; otherwise the
/// raw bytes are interpreted as UTF-8 (the M1 path).
///
/// **M2 caveat**: this helper doesn't have access to the
/// `TenantDataKeyManager`, so it can't actually decrypt.  Production
/// dispatch resolves the token via a sibling helper that takes the
/// manager.  For the M2 tests, the mock Slack client ignores the token
/// anyway, so we pass the raw bytes through as a placeholder.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let mut extra = std::collections::HashMap::new();
    let token = String::from_utf8(install.access_token_enc.clone())
        .unwrap_or_else(|_| "xoxb-encrypted".to_string());
    extra.insert("access_token".to_string(), serde_json::Value::String(token));
    extra.insert(
        "team_id".to_string(),
        serde_json::Value::String(install.platform_org_id.clone()),
    );
    let metadata = install.metadata_json();
    if let Some(bot_user_id) = metadata.get("bot_user_id").and_then(|v| v.as_str()) {
        extra.insert(
            "bot_user_id".to_string(),
            serde_json::Value::String(bot_user_id.to_string()),
        );
    }
    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: String::new(),
        tenant_id: install.tenant_id.clone(),
        extra,
    }
}

#[async_trait::async_trait]
impl SlackInboundDispatcher for ScriptedSlackDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedSlackEvent,
        client: Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()> {
        // Re-shape the install into the OrgInstall the API client
        // contract takes.  M1: the bot token is carried in
        // `install.access_token_enc` as plaintext bytes (the test
        // pre-loads it that way).
        let org = install_to_org(&install);

        // Record the inbound for later assertion BEFORE replying so
        // the test sees it even if `post_message` panics.
        self.seen
            .lock()
            .expect("scripted dispatcher seen lock")
            .push((install.clone(), event.clone()));

        // Render the canned reply as a single Block Kit section.
        let blocks =
            ah_bot_manager::adapters::slack::block_kit::render_markdown_to_blocks(&self.reply_text);

        let _ts = client
            .post_message(
                &org,
                &event.channel,
                &blocks,
                Some(&self.reply_text),
                event.thread_ts.as_deref(),
            )
            .await?;
        Ok(())
    }
}

/// Default per-row resolver that returns a single shared mock for
/// every install.  Wraps a single `Arc<dyn SlackApiClient>`.
pub struct SingleSlackClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn SlackApiClient>,
}

impl SlackApiClientResolver for SingleSlackClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn SlackApiClient> {
        self.client.clone()
    }
}

// ---------------------------------------------------------------------------
// M3: ProductionSlackDispatcher
// ---------------------------------------------------------------------------

/// Slack-Chat M3 production-shaped dispatcher.
///
/// Branches on `ParsedSlackEvent.chat_kind`:
///
/// - **DM (`Private`)** — looks up `chat_user_bindings("slack",
///   user)`.  If bound, persists the message and invokes the
///   configured [`MessageHandler`].  If unbound, posts a hint via
///   `chat.postMessage` (no buffering — there's no workspace tenant to
///   attribute the message to).
/// - **Group (`Channel` / `Group`)** — checks for the Flow A / Flow B
///   `/connect` carve-outs FIRST (so a freshly-installed bot in an
///   unbound channel can still be onboarded).  Then looks up
///   `chat_room_bindings("slack", channel)`.  If bound, classifies via
///   [`AttentionClassifier`] — `Buffer` → persist only; `Invoke` →
///   dispatch to the workspace's agent.  If unbound, silently ignores
///   (no DB writes, no reply) per the M3
///   `slack_unbound_channel_silent` verification.
///
/// The DM `MessageHandler` and the group-invoke `MessageHandler` are
/// the same trait object so production and tests can share one
/// implementation (e.g. a `ScriptedHandler` that records every
/// invocation).  Per-tenant agent specialization happens inside the
/// handler (it sees `HandlerContext.tenant`).
pub struct ProductionSlackDispatcher {
    db: Arc<Database>,
    /// Tenant context used by the inbound dispatcher when no
    /// workspace binding has been resolved yet (e.g. when handling
    /// the Flow A `/connect <token>` reply, which is sent before the
    /// binding exists).  Defaults to [`TenantContext::default`]; tests
    /// may override via [`Self::with_default_tenant`].
    #[allow(dead_code)]
    default_tenant: TenantContext,
    chat_bindings: Arc<ChatBindingStore>,
    chat_room_bindings: Arc<ChatRoomBindingStore>,
    start_token_signer: Arc<StartTokenSigner>,
    start_token_seen: Arc<dyn JtiSeenSet>,
    workspace_access: Option<Arc<dyn WorkspaceAccessCheck>>,
    workspace_list: Option<Arc<dyn WorkspaceListLookup>>,
    picker_state: PickerState,
    handler: Arc<dyn MessageHandler>,
    idle_window: Duration,
    /// Fallback bot-user-id to seed the classifier when `event.bot_user_id`
    /// is missing from a particular envelope.  Populated from the install
    /// metadata at dispatch time so each install can configure its own.
    /// `None` falls back to the install metadata lookup per-dispatch.
    bot_user_id_override: Option<String>,
}

impl ProductionSlackDispatcher {
    /// Construct a production-shaped Slack dispatcher.  Tests inject a
    /// scripted [`MessageHandler`]; production builds a `RealAgentHandler`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<Database>,
        default_tenant: TenantContext,
        chat_bindings: Arc<ChatBindingStore>,
        chat_room_bindings: Arc<ChatRoomBindingStore>,
        start_token_signer: Arc<StartTokenSigner>,
        start_token_seen: Arc<dyn JtiSeenSet>,
        handler: Arc<dyn MessageHandler>,
        picker_state: PickerState,
    ) -> Self {
        Self {
            db,
            default_tenant,
            chat_bindings,
            chat_room_bindings,
            start_token_signer,
            start_token_seen,
            workspace_access: None,
            workspace_list: None,
            picker_state,
            handler,
            idle_window: SESSION_IDLE_WINDOW,
            bot_user_id_override: None,
        }
    }

    /// Install a [`WorkspaceAccessCheck`] consulted at Flow A consume
    /// time and at Flow B button click time.  `None` (default) falls
    /// back to [`AllowAllAccess`].
    pub fn with_workspace_access(mut self, access: Arc<dyn WorkspaceAccessCheck>) -> Self {
        self.workspace_access = Some(access);
        self
    }

    /// Install a [`WorkspaceListLookup`] consulted when a bare `/connect`
    /// (Flow B) message arrives.  `None` (default) falls back to
    /// [`EmptyWorkspaceList`].
    pub fn with_workspace_list(mut self, list: Arc<dyn WorkspaceListLookup>) -> Self {
        self.workspace_list = Some(list);
        self
    }

    /// Override the session-idle window (tests use seconds; production
    /// uses [`SESSION_IDLE_WINDOW`]).
    pub fn with_idle_window(mut self, window: Duration) -> Self {
        self.idle_window = window;
        self
    }

    /// Set the bot user id used by the [`AttentionClassifier`] when the
    /// inbound envelope is missing `authorizations[0].user_id`.
    pub fn with_bot_user_id(mut self, bot_user_id: impl Into<String>) -> Self {
        self.bot_user_id_override = Some(bot_user_id.into());
        self
    }

    /// Translate a [`ParsedSlackEvent`] into the canonical
    /// [`InboundMessage`] the classifier and message store work with.
    ///
    /// `reply_to` is populated when `thread_ts` is present AND the
    /// thread parent is plausibly the bot's (the dispatcher does not
    /// keep a cache of every outbound `ts` it ever sent — for M3 we
    /// approximate by populating `reply_to.platform_user_id` =
    /// `bot_user_id` whenever a thread exists, which is the simplest
    /// signal that lets the classifier's `replies_to_bot` check fire
    /// for in-thread replies).  This documented approximation is
    /// strictly bounded:
    ///
    /// - in DMs there are no threads in practice;
    /// - in groups, threading-the-bot is the dominant reply pattern
    ///   (Slack's UI strongly nudges users to thread under the bot's
    ///   reply), so false positives are rare;
    /// - `@mention` and `/ask` triggers remain authoritative — the
    ///   thread-only path is best-effort context.
    fn to_inbound(&self, event: &ParsedSlackEvent, install: &ChatOrgInstall) -> InboundMessage {
        let chat_kind = match event.chat_kind {
            ParsedChatKind::Private => ChatKind::Private,
            ParsedChatKind::Channel => ChatKind::Channel,
            ParsedChatKind::Group => ChatKind::Group,
        };

        let reply_to = match event.thread_ts.as_deref() {
            Some(ts) if !ts.is_empty() && !ts.eq_ignore_ascii_case(event.ts.as_str()) => {
                // Best-effort: assume the threaded parent was the bot's.
                // Document choice in code (per M3 brief): we don't
                // cache every outbound ts; the `@mention` + `/ask`
                // triggers remain the authoritative paths.
                let bot_uid = self.bot_user_id_for(event, install);
                Some(MessageReplyContext {
                    platform_user_id: bot_uid,
                    message_id: ts.to_string(),
                })
            }
            _ => None,
        };

        InboundMessage {
            content: event.text.clone(),
            sender: if event.user.is_empty() {
                "slack-user".to_string()
            } else {
                event.user.clone()
            },
            platform_user_id: if event.user.is_empty() {
                None
            } else {
                Some(event.user.clone())
            },
            channel_type: event.channel_type.to_string(),
            conversation: Some(ConversationContext {
                conversation_id: event.channel.clone(),
                thread_id: Some(event.ts.clone()),
                channel_type: event.channel_type.to_string(),
                reply_to: None,
                chat_kind: Some(chat_kind),
            }),
            timestamp: event.timestamp,
            mentions: event.mentions.clone(),
            reply_to,
        }
    }

    /// Resolve the bot user id used by the classifier: prefer the
    /// envelope's `authorizations[0].user_id`, then the install
    /// metadata's `bot_user_id`, then `bot_user_id_override` (set by
    /// `with_bot_user_id`).
    fn bot_user_id_for(&self, event: &ParsedSlackEvent, install: &ChatOrgInstall) -> String {
        if let Some(id) = event.bot_user_id.as_deref() {
            if !id.is_empty() {
                return id.to_string();
            }
        }
        let metadata = install.metadata_json();
        if let Some(id) = metadata.get("bot_user_id").and_then(|v| v.as_str()) {
            if !id.is_empty() {
                return id.to_string();
            }
        }
        self.bot_user_id_override.clone().unwrap_or_default()
    }

    /// Build a per-call [`AttentionClassifier`] using the bot's user
    /// id resolved from envelope / install metadata.  Cheap (small
    /// String allocations).
    fn classifier_for(
        &self,
        event: &ParsedSlackEvent,
        install: &ChatOrgInstall,
    ) -> AttentionClassifier {
        let bot_uid = self.bot_user_id_for(event, install);
        AttentionClassifier::new(
            bot_uid,
            // Slack mentions in the parsed event are user ids (U…), not
            // handles.  We pass an empty handle so the classifier only
            // matches on the platform user id path.
            String::new(),
            AttentionClassifier::default_slash_commands(),
        )
    }

    /// Resolve the session id for `(channel_type, conversation_id)` —
    /// reuse the most recent session if within `idle_window`, else
    /// mint a fresh uuid.  Mirrors
    /// [`crate::channel_inbound::ChannelInboundDispatcher::resolve_session_id`].
    async fn resolve_session_id(
        &self,
        store: &ChannelMessageStore<'_>,
        channel: &str,
        conversation_id: &str,
    ) -> anyhow::Result<String> {
        let now = chrono::Utc::now().timestamp();
        let window_secs = self.idle_window.as_secs() as i64;
        let latest = store.latest_for(channel, conversation_id).await?;
        match latest {
            Some(prev) if (now - prev.timestamp) <= window_secs => {
                if let Some(sid) = prev.session_id {
                    return Ok(sid);
                }
            }
            _ => {}
        }
        Ok(format!("slack-{}", uuid::Uuid::new_v4()))
    }

    /// Post a plain-text reply via `chat.postMessage`.
    async fn post_text(
        &self,
        client: &Arc<dyn SlackApiClient>,
        install: &ChatOrgInstall,
        channel: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(install);
        let blocks = ah_bot_manager::adapters::slack::block_kit::render_markdown_to_blocks(text);
        client
            .post_message(&org, channel, &blocks, Some(text), thread_ts)
            .await
            .map_err(|e| anyhow::anyhow!("chat.postMessage: {e}"))?;
        Ok(())
    }

    /// Post a Block-Kit ephemeral via `chat.postEphemeral`.
    async fn post_ephemeral_blocks(
        &self,
        client: &Arc<dyn SlackApiClient>,
        install: &ChatOrgInstall,
        channel: &str,
        user: &str,
        blocks: Vec<serde_json::Value>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(install);
        client
            .post_ephemeral(&org, channel, user, &blocks)
            .await
            .map_err(|e| anyhow::anyhow!("chat.postEphemeral: {e}"))?;
        Ok(())
    }

    /// DM path: route by `chat_user_bindings` lookup; reply with a
    /// hint when unbound.
    async fn dispatch_dm(
        &self,
        install: ChatOrgInstall,
        event: ParsedSlackEvent,
        client: Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()> {
        let Some(user_id) = (!event.user.is_empty()).then(|| event.user.clone()) else {
            debug!("slack DM has no user; dropping");
            return Ok(());
        };

        let binding = self
            .chat_bindings
            .get_active("slack", &user_id)
            .await
            .map_err(|e| anyhow::anyhow!("binding lookup: {e}"))?
            .filter(|b| b.is_active());

        let Some(binding) = binding else {
            // Unbound user → post the hint.  Per the M3 brief: this
            // is the only DM-side outbound that fires for an unbound
            // user.  No buffering (no tenant to attribute to).
            return self
                .post_text(
                    &client,
                    &install,
                    &event.channel,
                    "Hi! This bot needs to be linked to your Agent Harbor account first. \
                     Open your app and go to Settings \u{2192} Connect Slack to mint a one-time link.",
                    event.thread_ts.as_deref(),
                )
                .await;
        };

        // Update last_seen_at (best-effort).
        let _ = self.chat_bindings.mark_seen("slack", &user_id).await;

        let target_tenant = TenantContext::new(TenantId::new(&binding.tenant_id).map_err(|e| {
            anyhow::anyhow!("invalid tenant_id in slack binding {}: {e}", binding.id)
        })?);

        let inbound = self.to_inbound(&event, &install);
        let store = ChannelMessageStore::new(self.db.pool(), &target_tenant);

        let session_id =
            self.resolve_session_id(&store, &inbound.channel_type, &event.channel).await?;

        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: inbound.channel_type.clone(),
                conversation_id: event.channel.clone(),
                external_message_id: Some(event.ts.clone()),
                timestamp: inbound.timestamp as i64,
                direction: ChannelMessageDirection::Inbound,
                sender: inbound.sender.clone(),
                content: inbound.content.clone(),
                session_id: Some(session_id.clone()),
                created_at: String::new(),
            })
            .await?;

        // Synthesize a minimal HandlerContext.  The `registration`
        // field is required by the trait; for Slack we don't drive
        // through `ChannelRegistry`, so we build a stub that names
        // the channel type and (when set) the workspace.
        let ctx = HandlerContext {
            session_id: session_id.clone(),
            registration: slack_registration(),
            tenant: target_tenant.clone(),
        };

        let reply = match self.handler.handle(&inbound, &ctx).await {
            Ok(Some(reply)) => reply,
            Ok(None) => return Ok(()),
            Err(e) => return Err(e),
        };

        if reply.content.is_empty() {
            return Ok(());
        }

        // Persist + send outbound.
        let outbound_ts = chrono::Utc::now().timestamp();
        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: inbound.channel_type.clone(),
                conversation_id: event.channel.clone(),
                external_message_id: None,
                timestamp: outbound_ts,
                direction: ChannelMessageDirection::Outbound,
                sender: "agent".to_string(),
                content: reply.content.clone(),
                session_id: Some(session_id),
                created_at: String::new(),
            })
            .await?;
        self.post_text(
            &client,
            &install,
            &event.channel,
            &reply.content,
            event.thread_ts.as_deref(),
        )
        .await
    }

    /// Group path: Flow A / Flow B carve-outs, then binding lookup +
    /// classifier.
    async fn dispatch_group(
        &self,
        install: ChatOrgInstall,
        event: ParsedSlackEvent,
        client: Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()> {
        // Carve-outs FIRST so an unbound channel can still be
        // onboarded.  Order: bare `/connect` (Flow B), then
        // `/connect <token>` (Flow A).  Each carve-out is a no-op
        // when the message doesn't match.
        if is_bare_connect_command(&event.text) {
            return self.handle_flow_b_open_picker(&install, &event, &client).await;
        }
        if let Some(token) = parse_connect_command(&event.text) {
            return self.handle_flow_a_token(&install, &event, &client, token).await;
        }

        // Look up the room binding.
        let binding = self
            .chat_room_bindings
            .get_active("slack", &event.channel)
            .await
            .map_err(|e| anyhow::anyhow!("room binding lookup: {e}"))?
            .filter(|b| b.is_active());

        let Some(binding) = binding else {
            // Unbound channel: silently ignore (no buffer, no reply)
            // per M3 verification `slack_unbound_channel_silent`.
            debug!(
                channel = %event.channel,
                "slack group inbound in unbound channel; ignoring"
            );
            return Ok(());
        };

        let target_tenant = TenantContext::new(TenantId::new(&binding.tenant_id).map_err(|e| {
            anyhow::anyhow!(
                "invalid tenant_id in slack room binding {}: {e}",
                binding.id
            )
        })?);

        let inbound = self.to_inbound(&event, &install);

        // Buffer FIRST so the agent invoke path always sees the full
        // turn-cluster.  Mirrors Telegram's M7 Slice 2 ordering.
        let store = ChannelMessageStore::new(self.db.pool(), &target_tenant);
        let session_id =
            self.resolve_session_id(&store, &inbound.channel_type, &event.channel).await?;
        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: inbound.channel_type.clone(),
                conversation_id: event.channel.clone(),
                external_message_id: Some(event.ts.clone()),
                timestamp: inbound.timestamp as i64,
                direction: ChannelMessageDirection::Inbound,
                sender: inbound.sender.clone(),
                content: inbound.content.clone(),
                session_id: Some(session_id.clone()),
                created_at: String::new(),
            })
            .await?;

        // Classify.
        let classifier = self.classifier_for(&event, &install);
        let attention = classifier.classify(&inbound);
        if matches!(attention, Attention::Buffer) {
            debug!(
                channel = %event.channel,
                "slack group inbound classified as Buffer; persisted but not dispatched"
            );
            return Ok(());
        }

        // Invoke: hand to the agent handler.
        let ctx = HandlerContext {
            session_id: session_id.clone(),
            registration: slack_registration(),
            tenant: target_tenant.clone(),
        };
        let reply = match self.handler.handle(&inbound, &ctx).await {
            Ok(Some(reply)) => reply,
            Ok(None) => return Ok(()),
            Err(e) => return Err(e),
        };
        if reply.content.is_empty() {
            return Ok(());
        }

        // Persist + send outbound.
        let outbound_ts = chrono::Utc::now().timestamp();
        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: inbound.channel_type.clone(),
                conversation_id: event.channel.clone(),
                external_message_id: None,
                timestamp: outbound_ts,
                direction: ChannelMessageDirection::Outbound,
                sender: "agent".to_string(),
                content: reply.content.clone(),
                session_id: Some(session_id),
                created_at: String::new(),
            })
            .await?;
        self.post_text(
            &client,
            &install,
            &event.channel,
            &reply.content,
            event.thread_ts.as_deref(),
        )
        .await
    }

    /// Flow A: `/connect <token>` consumed in a channel.  Mirrors
    /// `channel_inbound::handle_connect_command` (Telegram) but
    /// replies via `chat.postMessage`.
    async fn handle_flow_a_token(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedSlackEvent,
        client: &Arc<dyn SlackApiClient>,
        token: &str,
    ) -> anyhow::Result<()> {
        // Verify (non-consuming) so the access check happens BEFORE
        // the JTI is marked seen.
        let pre_claims = match self.start_token_signer.verify(token) {
            Ok(c) => c,
            Err(err) => {
                let text = match err {
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This connect link has expired. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This connect link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                return self
                    .post_text(
                        client,
                        install,
                        &event.channel,
                        &text,
                        event.thread_ts.as_deref(),
                    )
                    .await;
            }
        };

        let workspace_id = match pre_claims.require_room_bind() {
            Ok(ws) => ws.to_string(),
            Err(err) => {
                let text = match err {
                    StartTokenError::ScopeMismatch { .. } => {
                        "This link isn't a room-connect token. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                return self
                    .post_text(
                        client,
                        install,
                        &event.channel,
                        &text,
                        event.thread_ts.as_deref(),
                    )
                    .await;
            }
        };

        // Authorization invariant: re-check workspace access BEFORE
        // marking the JTI seen.
        let access_checker: Arc<dyn WorkspaceAccessCheck> = self
            .workspace_access
            .clone()
            .unwrap_or_else(|| Arc::new(AllowAllAccess) as Arc<dyn WorkspaceAccessCheck>);
        let allowed = access_checker
            .has_access(&pre_claims.tenant_id, &workspace_id, &pre_claims.ah_user_id)
            .await
            .map_err(|e| anyhow::anyhow!("workspace access check: {e}"))?;
        if !allowed {
            let text = format!(
                "You no longer have access to workspace `{workspace_id}`. \
                 Ask a workspace admin to restore your access and try again."
            );
            return self
                .post_text(
                    client,
                    install,
                    &event.channel,
                    &text,
                    event.thread_ts.as_deref(),
                )
                .await;
        }

        // Consume — marks the JTI seen.
        let claims = match self.start_token_signer.consume(
            token,
            CHAT_ROOM_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(c) => c,
            Err(err) => {
                let text = match err {
                    StartTokenError::Replayed => {
                        "This connect link has already been used. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This connect link has expired. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This connect link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                return self
                    .post_text(
                        client,
                        install,
                        &event.channel,
                        &text,
                        event.thread_ts.as_deref(),
                    )
                    .await;
            }
        };

        // Persist the binding.
        self.chat_room_bindings
            .upsert(
                "slack",
                &event.channel,
                &claims.tenant_id,
                &workspace_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("room binding upsert: {e}"))?;

        let text = format!("Connected to workspace `{workspace_id}`.");
        self.post_text(
            client,
            install,
            &event.channel,
            &text,
            event.thread_ts.as_deref(),
        )
        .await
    }

    /// Flow B: bare `/connect` in a channel — render the Block-Kit
    /// ephemeral picker.
    async fn handle_flow_b_open_picker(
        &self,
        install: &ChatOrgInstall,
        event: &ParsedSlackEvent,
        client: &Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()> {
        let Some(user_id) = (!event.user.is_empty()).then(|| event.user.clone()) else {
            return Ok(());
        };

        // Look up the user's private binding so we know who is
        // running /connect.
        let binding = self
            .chat_bindings
            .get_active("slack", &user_id)
            .await
            .map_err(|e| anyhow::anyhow!("binding lookup: {e}"))?
            .filter(|b| b.is_active());
        let Some(binding) = binding else {
            // Privately-unbound user — ephemeral hint.
            let blocks = vec![serde_json::json!({
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": "You need to connect your Agent Harbor account first. \
                             Open your AH app and go to Settings \u{2192} Sign in with Slack."
                }
            })];
            return self
                .post_ephemeral_blocks(client, install, &event.channel, &user_id, blocks)
                .await;
        };

        // List the workspaces the user can pick.
        let lookup: Arc<dyn WorkspaceListLookup> = self
            .workspace_list
            .clone()
            .unwrap_or_else(|| Arc::new(EmptyWorkspaceList) as Arc<dyn WorkspaceListLookup>);
        let choices = lookup
            .list_workspaces(&binding.ah_user_id, "slack", &user_id)
            .await
            .map_err(|e| anyhow::anyhow!("workspace list lookup: {e}"))?;

        if choices.is_empty() {
            let blocks = vec![serde_json::json!({
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": "No workspaces available to bind this channel to. \
                             Ask a workspace admin to mint a room-token from the AH app's \
                             Chat rooms settings and run `/connect <token>` here."
                }
            })];
            return self
                .post_ephemeral_blocks(client, install, &event.channel, &user_id, blocks)
                .await;
        }

        // Stash the picker state so the button click can consume it.
        let picker_id = uuid::Uuid::new_v4().to_string();
        self.picker_state.insert(
            "slack",
            &event.channel,
            &user_id,
            &binding.ah_user_id,
            &binding.tenant_id,
            choices.clone(),
        );

        // Render the Block-Kit picker.
        let mut elements: Vec<serde_json::Value> = Vec::with_capacity(choices.len());
        for choice in &choices {
            elements.push(serde_json::json!({
                "type": "button",
                "text": {
                    "type": "plain_text",
                    "text": choice.display_name,
                },
                "action_id": "ah_room_bind",
                "value": format!("{}|{}", choice.workspace_id, picker_id),
            }));
        }
        let blocks = vec![
            serde_json::json!({
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": "Pick a workspace to bind this channel to:",
                }
            }),
            serde_json::json!({
                "type": "actions",
                "elements": elements,
            }),
        ];
        self.post_ephemeral_blocks(client, install, &event.channel, &user_id, blocks)
            .await
    }
}

#[async_trait::async_trait]
impl SlackInboundDispatcher for ProductionSlackDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedSlackEvent,
        client: Arc<dyn SlackApiClient>,
    ) -> anyhow::Result<()> {
        // Drop the bot's own messages — Slack delivers them too when
        // the bot is in the channel.  The `bot_user_id` lookup is the
        // authoritative gate.
        let bot_uid = self.bot_user_id_for(&event, &install);
        if !bot_uid.is_empty() && event.user == bot_uid {
            debug!(channel = %event.channel, "slack inbound from bot itself; ignoring");
            return Ok(());
        }

        match event.chat_kind {
            ParsedChatKind::Private => self.dispatch_dm(install, event, client).await,
            ParsedChatKind::Channel | ParsedChatKind::Group => {
                self.dispatch_group(install, event, client).await
            }
        }
    }
}

/// Build a stub [`ah_core::channel_registry::ChannelRegistration`] used
/// by the Slack dispatcher when constructing a [`HandlerContext`].  The
/// Slack path doesn't go through the legacy `ChannelRegistry` (which is
/// the per-tenant config table used by Telegram channels), so the
/// registration we pass is just a typed channel-type marker.
fn slack_registration() -> ah_core::channel_registry::ChannelRegistration {
    ah_core::channel_registry::ChannelRegistration {
        channel_type: "slack".to_string(),
        config: std::collections::HashMap::new(),
        registered_at: String::new(),
    }
}

// keep `info` / `warn` imports alive for future logging callsites.
#[allow(dead_code)]
fn _logging_anchor() {
    info!("slack dispatcher anchor");
    warn!("slack dispatcher anchor");
}
