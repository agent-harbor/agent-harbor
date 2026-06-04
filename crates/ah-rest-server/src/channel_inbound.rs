// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Inbound channel-message dispatcher.
//!
//! Runs as a background task alongside the REST server.  Drains
//! `ChannelRouter::subscribe_all()`, gates each `InboundMessage` against the
//! channel registration's configured `chat_id`, persists it to the
//! `channel_messages` table, resolves the chat's "current session"
//! (30 min idle window — new session when the gap exceeds it), hands the
//! message to a pluggable [`MessageHandler`] for processing, persists the
//! handler's reply, and routes it back through the same `ChannelRouter`
//! with `ConversationContext.thread_id` set from the inbound message id.
//!
//! The [`MessageHandler`] indirection lets production code wire in an
//! agent-spawning handler while the unit/L2 tests inject a scripted one.
//! The bundled [`AckHandler`] returns a canned acknowledgement — useful
//! as a default and as a smoke test that the inbound→outbound loop works
//! end-to-end without an agent runtime.

use ah_bot_manager::{
    CHAT_ROOM_BIND_SCOPE, ChatBindingStore, ChatRoomBindingStore, JtiSeenSet, StartTokenError,
    StartTokenSigner,
};
use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{
    ChannelMessage, ChannelRouter, ChatKind, ConversationContext, InboundMessage, MessageId,
    Urgency,
};
use ah_local_db::{
    ChannelMessageDirection, ChannelMessageRecord, ChannelMessageStore, Database, TenantContext,
    TenantId,
};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Scope embedded in every M6 deep-link onboarding token (per-user
/// platform-bot binding).  M2 used `"telegram-bind"`; the M6 unification
/// rename made this network-agnostic so the same scope applies to
/// future Slack / Discord / Teams onboarding flows.
pub const CHAT_USER_BIND_SCOPE: &str = "user-bind";

/// Workspace-level access check used by the M7 `/connect <token>`
/// handler at consume time.
///
/// The room dispatcher re-verifies that the JWT's
/// `issued_to_ah_user_id` still has access to the named workspace
/// before inserting a `chat_room_bindings` row.  If access was revoked
/// between mint and consumption, the binding MUST NOT be created and
/// the JTI MUST NOT be marked seen (so the user can retry once access
/// is restored, before the token expires).  See
/// `External-Conversation-Routing.md` §"Authorization invariant".
///
/// Object-safe and async-friendly: implementors return a future from
/// `has_access`.  Slice 1 default is [`AllowAllAccess`] which gates only
/// on tenant membership (any tenant member can mint and consume a
/// room-token for any workspace in that tenant); Slice 2/3 will tighten
/// this to a real workspace-membership check once the membership table
/// surfaces in the relevant trait.
pub trait WorkspaceAccessCheck: Send + Sync {
    /// Return `true` when `ah_user_id` currently has access to the
    /// named `(tenant_id, workspace_id)`.  Concrete impls are expected
    /// to perform a fast DB lookup; long-running calls block dispatcher
    /// progress.
    fn has_access<'a>(
        &'a self,
        tenant_id: &'a str,
        workspace_id: &'a str,
        ah_user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, anyhow::Error>> + Send + 'a>>;
}

/// Default [`WorkspaceAccessCheck`] used by the Slice 1 dispatcher: every
/// caller is treated as having access to every workspace in their
/// tenant.  Tests override this to simulate revoked-access scenarios.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAllAccess;

impl WorkspaceAccessCheck for AllowAllAccess {
    fn has_access<'a>(
        &'a self,
        _tenant_id: &'a str,
        _workspace_id: &'a str,
        _ah_user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, anyhow::Error>> + Send + 'a>>
    {
        Box::pin(async move { Ok(true) })
    }
}

/// Reply text shown to an unbound Telegram user who DMs the platform bot.
///
/// Hard-coded text rather than a config string: M2 is a single shared bot,
/// the app URL is fixed per-deployment, and tests assert on a stable
/// substring (`"Connect Telegram"`) — see `dispatcher_replies_with_link_hint_for_unbound_user`.
pub const TELEGRAM_LINK_HINT_TEMPLATE: &str = "Hi! This bot needs to be linked to your Agent Harbor account first. \
Open your app and go to Settings → Connect Telegram to mint a one-time link.";

/// Hooks the dispatcher needs to honor M2's deep-link onboarding flow on
/// the shared platform bot AND the M7 group-room `/connect` flow.
/// Bundled together so the constructor stays readable.
#[derive(Clone)]
pub struct PlatformBotHooks {
    /// Tenant-agnostic store of `(channel_type, platform_user_id) →
    /// tenant/user` bindings.  M6 renamed from `TelegramBindingStore`
    /// to support every chat network.
    pub bindings: Arc<ChatBindingStore>,
    /// Start-token signer for verifying `/start <token>` AND
    /// `/connect <token>` payloads (both reuse the same Ed25519 key
    /// material; only the JWT `scope` claim differs).
    pub start_token_signer: Arc<StartTokenSigner>,
    /// Persistent JTI seen-set so replays are caught across restarts.
    pub start_token_seen: Arc<dyn JtiSeenSet>,
    /// M7 Slice 1: per-room workspace pinning store, consulted by the
    /// dispatcher on every group inbound.  `None` (legacy) disables the
    /// group-room path — all inbound is routed through the existing
    /// per-user binding lookup regardless of chat type.
    #[allow(missing_docs)] // (the field doc above covers it)
    pub room_bindings: Option<Arc<ChatRoomBindingStore>>,
    /// M7 Slice 1: workspace-level access check called at
    /// `/connect <token>` consume time to re-verify the issuer's
    /// authorization.  `None` falls back to [`AllowAllAccess`] (every
    /// caller has access).  See the trait doc for the role this plays
    /// in the "rejection is final" invariant.
    pub workspace_access: Option<Arc<dyn WorkspaceAccessCheck>>,
}

/// Time gap that ends an inbound chat session.  A new inbound message
/// arriving more than this long after the last message in the same
/// conversation starts a fresh session id.
pub const SESSION_IDLE_WINDOW: Duration = Duration::from_secs(30 * 60);

/// Return `Some(token)` when the message body looks like Telegram's
/// `/start <token>` deep-link payload.  Accepts the canonical form
/// (literal `/start ` prefix + non-whitespace token) and tolerates the
/// `@BotName` suffix on the command keyword (e.g.
/// `/start@AgentHarborBot foo`).  Strict on the keyword itself —
/// `/starting` and similar do NOT match.
pub fn parse_start_command(content: &str) -> Option<&str> {
    parse_command_with_arg(content, "/start")
}

/// M7: return `Some(token)` when the message body looks like
/// `/connect <token>` (the group-room Flow A binding command).  Mirrors
/// [`parse_start_command`]'s `@bot` tolerance and strict-keyword
/// matching so `/connecting` (or similar) does not match.  Returning
/// `Some("")` is impossible — empty/missing argument yields `None`.
///
/// Slice 2 will add a no-arg `/connect` form for Flow B; for now we
/// only recognize the with-token variant.
pub fn parse_connect_command(content: &str) -> Option<&str> {
    parse_command_with_arg(content, "/connect")
}

fn parse_command_with_arg<'a>(content: &'a str, command: &str) -> Option<&'a str> {
    let trimmed = content.trim();
    let after = trimmed.strip_prefix(command)?;
    let first = after.chars().next();
    let rest = match first {
        None => return None,
        Some(c) if c.is_whitespace() => after,
        Some('@') => match after.find(char::is_whitespace) {
            Some(idx) => &after[idx..],
            None => "",
        },
        Some(_) => return None,
    };
    let token = rest.trim();
    if token.is_empty() { None } else { Some(token) }
}

/// What a [`MessageHandler`] returns when asked to process an inbound message.
#[derive(Debug, Clone)]
pub struct HandlerReply {
    /// Text to deliver to the user via the channel router.  Empty means "no
    /// reply" (handler chose not to respond).
    pub content: String,
    /// Optional title prefix (rendered by some channels as bold).
    pub title: Option<String>,
    /// Urgency for routing.
    pub urgency: Urgency,
}

impl HandlerReply {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            title: None,
            urgency: Urgency::Normal,
        }
    }
}

/// Per-inbound-message context handed to a [`MessageHandler`].
#[derive(Debug, Clone)]
pub struct HandlerContext {
    /// Resolved session id for this chat turn-cluster.
    pub session_id: String,
    /// The matched channel registration (so handlers can read `agent`,
    /// `workspace`, `model`).
    pub registration: ChannelRegistration,
    /// Tenant the registry/store are scoped to.
    pub tenant: TenantContext,
}

/// Pluggable processor for inbound channel messages.
///
/// Returning `Ok(None)` means "don't reply through the channel" — useful
/// for handlers that route the work elsewhere (e.g. into a long-running
/// agent session that will produce replies asynchronously through the
/// session-event subscription path).
#[async_trait::async_trait]
pub trait MessageHandler: Send + Sync {
    async fn handle(
        &self,
        message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>>;
}

/// Handler that shells out to a real coding agent (`claude`, `codex`, …)
/// in non-interactive mode for each inbound message.
///
/// The agent binary is invoked once per message with the inbound text
/// passed as the prompt argument (via the agent-specific `--print` /
/// `--prompt` flag).  Stdout is captured and returned as the reply.
///
/// **No session continuity yet** — the agent is spawned fresh per
/// message and has no memory of prior turns in the same conversation.
/// Multi-turn session reuse is a follow-up that hooks into
/// `TaskController::inject_message`.
pub struct RealAgentHandler {
    /// Binary name (resolved against `$PATH`) or absolute path.
    binary: String,
    /// Extra args inserted before the prompt arg.
    extra_args: Vec<String>,
    /// Working directory the agent runs in.
    workspace: std::path::PathBuf,
    /// How the prompt is passed.  `claude` uses `--print <text>`;
    /// `codex` uses `--prompt <text>`.  Anything else: caller picks.
    prompt_flag: String,
    /// Cap on agent runtime per message.
    timeout: Duration,
}

impl RealAgentHandler {
    /// Build a handler for one of the agents this codebase already knows
    /// about (`claude`, `codex`).  Falls back to `--prompt` for unknown
    /// names; configure further with [`with_prompt_flag`].
    pub fn for_agent(agent: &str, workspace: std::path::PathBuf) -> Self {
        let prompt_flag = match agent {
            "claude" => "--print",
            _ => "--prompt",
        };
        Self {
            binary: agent.to_string(),
            extra_args: Vec::new(),
            workspace,
            prompt_flag: prompt_flag.to_string(),
            timeout: Duration::from_secs(120),
        }
    }

    pub fn with_extra_args(mut self, args: Vec<String>) -> Self {
        self.extra_args = args;
        self
    }

    pub fn with_prompt_flag(mut self, flag: impl Into<String>) -> Self {
        self.prompt_flag = flag.into();
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait::async_trait]
impl MessageHandler for RealAgentHandler {
    async fn handle(
        &self,
        message: &InboundMessage,
        _ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>> {
        let mut cmd = tokio::process::Command::new(&self.binary);
        cmd.args(&self.extra_args);
        cmd.arg(&self.prompt_flag);
        cmd.arg(&message.content);
        cmd.current_dir(&self.workspace);
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        info!(
            agent = %self.binary,
            cwd = %self.workspace.display(),
            "spawning agent for inbound chat message"
        );

        let child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                warn!(error = %e, agent = %self.binary, "failed to spawn agent");
                return Ok(Some(HandlerReply::text(format!(
                    "Sorry — couldn't launch `{}`: {}",
                    self.binary, e
                ))));
            }
        };

        let output = match tokio::time::timeout(self.timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                warn!(error = %e, "agent subprocess error");
                return Ok(Some(HandlerReply::text(format!(
                    "Agent subprocess error: {e}"
                ))));
            }
            Err(_) => {
                warn!(timeout_secs = self.timeout.as_secs(), "agent timed out");
                return Ok(Some(HandlerReply::text(format!(
                    "Agent did not respond within {}s.",
                    self.timeout.as_secs()
                ))));
            }
        };

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(
                status = ?output.status,
                stderr = %stderr,
                "agent exited with non-zero status"
            );
            return Ok(Some(HandlerReply::text(format!(
                "Agent exited with {}: {}",
                output.status,
                stderr.lines().next().unwrap_or("").trim()
            ))));
        }

        let reply_text = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if reply_text.is_empty() {
            Ok(Some(HandlerReply::text(
                "(agent produced no output)".to_string(),
            )))
        } else {
            Ok(Some(HandlerReply::text(reply_text)))
        }
    }
}

/// Trivial default handler that acknowledges every inbound message with a
/// canned reply.  Useful as a smoke handler in tests and as a stand-in
/// when no real agent is wired up yet.
pub struct AckHandler;

#[async_trait::async_trait]
impl MessageHandler for AckHandler {
    async fn handle(
        &self,
        message: &InboundMessage,
        _ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>> {
        Ok(Some(HandlerReply::text(format!(
            "Received: {}",
            message.content
        ))))
    }
}

/// Background dispatcher for inbound channel messages.
pub struct ChannelInboundDispatcher {
    db: Arc<Database>,
    router: Arc<ChannelRouter>,
    registry: ChannelRegistry,
    tenant: TenantContext,
    handler: Arc<dyn MessageHandler>,
    /// Override the idle window (tests use seconds; production uses
    /// `SESSION_IDLE_WINDOW`).
    idle_window: Duration,
    /// M2: per-channel `purpose` markers.  `Some("platform")` means the
    /// dispatcher should route by `telegram_user_bindings` lookup rather
    /// than the M0-era static chat_id gate.  Keyed by `channel_type`.
    purposes: std::collections::HashMap<String, String>,
    /// M2 platform-bot hooks.  When `None`, the dispatcher falls back to
    /// the M0/M1 chat_id-gated behavior.
    platform_hooks: Option<PlatformBotHooks>,
    /// M5: when this dispatcher belongs to a branded-bot worker (per
    /// `BotSupervisor`), the channels row id is recorded here so the
    /// `/start <token>` handler can require `claims.bot_channel_id ==
    /// Some(this_row_id)`.  When `None`, the dispatcher accepts any
    /// token whose `bot_channel_id` is `None` (M2 platform-bot path).
    bot_channel_id: Option<String>,
}

impl ChannelInboundDispatcher {
    pub fn new(
        db: Arc<Database>,
        router: Arc<ChannelRouter>,
        registry: ChannelRegistry,
        tenant: TenantContext,
        handler: Arc<dyn MessageHandler>,
    ) -> Self {
        Self {
            db,
            router,
            registry,
            tenant,
            handler,
            idle_window: SESSION_IDLE_WINDOW,
            purposes: std::collections::HashMap::new(),
            platform_hooks: None,
            bot_channel_id: None,
        }
    }

    /// M5: tag this dispatcher with the `channels` row id it serves.
    /// Used by branded-bot workers so the `/start` handler can enforce
    /// per-team start-token scoping (a token minted for team A's bot
    /// cannot be redeemed via team B's bot).
    pub fn with_bot_channel_id(mut self, channel_id: impl Into<String>) -> Self {
        self.bot_channel_id = Some(channel_id.into());
        self
    }

    /// Test-only override for the session-idle window.
    pub fn with_idle_window(mut self, window: Duration) -> Self {
        self.idle_window = window;
        self
    }

    /// Mark a channel type as a platform bot (M2: deep-link onboarding).
    /// The dispatcher then routes incoming messages on that channel by
    /// looking up `telegram_user_id` in [`PlatformBotHooks::bindings`]
    /// instead of matching on the static `chat_id`.
    pub fn with_platform_purpose(mut self, channel_type: impl Into<String>) -> Self {
        self.purposes.insert(channel_type.into(), "platform".to_string());
        self
    }

    /// Install the M2 platform-bot hooks (binding store, start-token
    /// signer, JTI seen-set).  Without these hooks the dispatcher treats
    /// every channel as a legacy chat_id-gated row.
    pub fn with_platform_hooks(mut self, hooks: PlatformBotHooks) -> Self {
        self.platform_hooks = Some(hooks);
        self
    }

    /// Replace the handler.  Used by `Server::with_chat_handler` so tests
    /// can keep the dispatcher's registry/db wiring but inject a scripted
    /// message processor.
    pub fn replace_handler(mut self, handler: Arc<dyn MessageHandler>) -> Self {
        self.handler = handler;
        self
    }

    /// Run the dispatch loop until the inbound stream closes.
    ///
    /// Returns `Ok(())` when the underlying channel router drops the
    /// inbound stream (process shutdown).  Per-message handler errors are
    /// logged and do not stop the loop.
    pub async fn run(self) -> anyhow::Result<()> {
        let Some(mut inbound) = self.router.subscribe_all() else {
            info!("no inbound-capable channels; chat dispatcher exiting");
            return Ok(());
        };

        info!(
            channels = ?self.registry.channels.keys().collect::<Vec<_>>(),
            "channel inbound dispatcher started"
        );
        while let Some(msg) = inbound.recv().await {
            if let Err(e) = self.handle_one(msg).await {
                warn!(error = %e, "channel inbound dispatch error");
            }
        }
        info!("channel inbound dispatcher stopped");
        Ok(())
    }

    /// Test seam: process a single message synchronously.
    pub async fn handle_one(&self, msg: InboundMessage) -> anyhow::Result<()> {
        debug!(
            channel = %msg.channel_type,
            sender = %msg.sender,
            "dispatcher received inbound message"
        );
        let Some(conv) = msg.conversation.clone() else {
            debug!("inbound message has no ConversationContext; dropping");
            return Ok(());
        };

        // M2 fork: when the channel is the platform bot, route by
        // telegram_user_bindings lookup instead of the M0 chat_id gate.
        // /start commands carve out their own subpath that mints/refreshes
        // the binding.
        if self.is_platform_channel(&msg.channel_type) {
            return self.handle_platform_inbound(msg, conv).await;
        }

        let registration = match self.matching_registration(&msg, &conv) {
            Some(r) => r,
            None => {
                debug!(
                    channel = %msg.channel_type,
                    conversation = %conv.conversation_id,
                    "no matching channel registration; dropping inbound message"
                );
                return Ok(());
            }
        };

        self.dispatch_to_handler(msg, conv, registration, self.tenant.clone()).await
    }

    /// Shared "we have a tenant, drive the agent" path used by both the
    /// legacy chat_id-gated and the M2 binding-routed branches.
    async fn dispatch_to_handler(
        &self,
        msg: InboundMessage,
        conv: ConversationContext,
        registration: ChannelRegistration,
        target_tenant: TenantContext,
    ) -> anyhow::Result<()> {
        let store = ChannelMessageStore::new(self.db.pool(), &target_tenant);

        let session_id = self
            .resolve_session_id(&store, &msg.channel_type, &conv.conversation_id)
            .await?;

        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: msg.channel_type.clone(),
                conversation_id: conv.conversation_id.clone(),
                external_message_id: conv.thread_id.clone(),
                timestamp: msg.timestamp as i64,
                direction: ChannelMessageDirection::Inbound,
                sender: msg.sender.clone(),
                content: msg.content.clone(),
                session_id: Some(session_id.clone()),
                created_at: String::new(),
            })
            .await?;

        let ctx = HandlerContext {
            session_id: session_id.clone(),
            registration: registration.clone(),
            tenant: target_tenant.clone(),
        };

        let reply = match self.handler.handle(&msg, &ctx).await {
            Ok(Some(reply)) => reply,
            Ok(None) => return Ok(()),
            Err(e) => return Err(e),
        };

        if reply.content.is_empty() {
            return Ok(());
        }

        self.route_reply(&msg, &conv, reply, &session_id, &store).await
    }

    async fn route_reply(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
        reply: HandlerReply,
        session_id: &str,
        store: &ChannelMessageStore<'_>,
    ) -> anyhow::Result<()> {
        let outbound = ChannelMessage {
            id: MessageId::new(),
            content: reply.content.clone(),
            urgency: reply.urgency,
            title: reply.title.clone(),
            category: Some("chat_reply".to_string()),
            conversation: Some(ConversationContext {
                conversation_id: conv.conversation_id.clone(),
                thread_id: conv.thread_id.clone(),
                channel_type: msg.channel_type.clone(),
                reply_to: None,
                chat_kind: conv.chat_kind,
            }),
        };

        let routed = self.router.route_to_channel(&msg.channel_type, &outbound);
        let outbound_ts = chrono::Utc::now().timestamp();
        store
            .insert(&ChannelMessageRecord {
                id: 0,
                channel_type: msg.channel_type.clone(),
                conversation_id: conv.conversation_id.clone(),
                external_message_id: None,
                timestamp: outbound_ts,
                direction: ChannelMessageDirection::Outbound,
                sender: "agent".to_string(),
                content: reply.content,
                session_id: Some(session_id.to_string()),
                created_at: String::new(),
            })
            .await?;

        if let Err(e) = routed {
            warn!(error = %e, "outbound chat reply not delivered through router");
        }
        Ok(())
    }

    fn is_platform_channel(&self, channel_type: &str) -> bool {
        self.purposes.get(channel_type).map(|s| s == "platform").unwrap_or(false)
    }

    /// M5: enforce per-team start-token scoping.
    ///
    /// - When the dispatcher carries no `bot_channel_id` (it's the
    ///   platform-bot dispatcher), accept only tokens whose
    ///   `bot_channel_id` claim is `None` (platform-bot tokens).
    /// - When the dispatcher belongs to a branded-bot row, accept
    ///   only tokens whose `bot_channel_id` claim equals the row id.
    fn start_token_scope_matches(&self, claims: &ah_bot_manager::StartTokenClaims) -> bool {
        match (&self.bot_channel_id, &claims.bot_channel_id) {
            (None, None) => true,
            (Some(our_id), Some(claim_id)) => our_id == claim_id,
            _ => false,
        }
    }

    /// M2 platform-bot dispatch path.
    async fn handle_platform_inbound(
        &self,
        msg: InboundMessage,
        conv: ConversationContext,
    ) -> anyhow::Result<()> {
        let Some(hooks) = self.platform_hooks.as_ref().cloned() else {
            // Mis-configuration: caller declared a platform purpose but
            // never installed the hooks.  Refuse to route in either
            // direction so we don't leak bindings the operator hasn't
            // wired up.
            warn!(
                channel = %msg.channel_type,
                "platform purpose configured but PlatformBotHooks missing; dropping inbound"
            );
            return Ok(());
        };

        // Find the matching registration: for the platform bot, any
        // active registration with the same channel_type counts (we
        // don't gate on chat_id).
        let registration = self.registry.channels.get(&msg.channel_type).cloned();
        let Some(registration) = registration else {
            debug!(
                channel = %msg.channel_type,
                "no platform-bot registration; dropping"
            );
            return Ok(());
        };

        // M7 Slice 1: fork on the inbound chat type.  Group-style chats
        // (Group / Supergroup / Channel) consult `chat_room_bindings`;
        // private chats (and any message without a chat_kind, for back-
        // compat) consult the existing per-user `chat_user_bindings`.
        let is_group = conv.chat_kind.map(ChatKind::is_group).unwrap_or(false);
        if is_group {
            return self.handle_group_inbound(msg, conv, hooks, registration).await;
        }

        // `/start <token>` carves out an onboarding subpath that ignores
        // any pre-existing binding for this user.
        if let Some(token) = parse_start_command(&msg.content) {
            return self.handle_start_command(token, &msg, &conv, &hooks, &registration).await;
        }

        // Otherwise we need a binding for this (channel_type,
        // platform_user_id).  Without one, reply with the hint and do
        // not dispatch.
        let Some(user_id) = msg.platform_user_id.as_deref() else {
            debug!("platform-bot inbound has no platform_user_id; dropping");
            return Ok(());
        };
        let channel_type = msg.channel_type.as_str();

        let binding = hooks
            .bindings
            .get_active(channel_type, user_id)
            .await
            .map_err(|e| anyhow::anyhow!("binding store lookup: {e}"))?;

        let Some(binding) = binding.filter(|b| b.is_active()) else {
            return self.reply_with_link_hint(&msg, &conv, &hooks, &registration).await;
        };

        // Update last_seen_at (best-effort).
        let _ = hooks.bindings.mark_seen(channel_type, user_id).await;

        // Route to the bound tenant's agent (replaces the M0 per-channel
        // chat_id gate).
        let target_tenant = TenantContext::new(TenantId::new(&binding.tenant_id).map_err(|e| {
            anyhow::anyhow!(
                "invalid tenant_id in binding row {} (channel={}, platform_user={}): {e}",
                binding.id,
                binding.channel_type,
                binding.platform_user_id,
            )
        })?);
        self.dispatch_to_handler(msg, conv, registration, target_tenant).await
    }

    /// Reply with the "go bind your account" hint without dispatching
    /// anywhere.  The reply is persisted under the dispatcher's default
    /// tenant (platform rows have no tenant scope).
    async fn reply_with_link_hint(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
        _hooks: &PlatformBotHooks,
        _registration: &ChannelRegistration,
    ) -> anyhow::Result<()> {
        let reply = HandlerReply {
            content: TELEGRAM_LINK_HINT_TEMPLATE.to_string(),
            title: None,
            urgency: Urgency::Normal,
        };
        // Persist under self.tenant (defaults to tenant zero in single-
        // user setups); the platform bot has no tenant scope of its own.
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
        // No session for unbound users — we explicitly do not dispatch
        // to a handler.  Skip the inbound insert (no tenant to attach
        // it to) and just send the hint.
        self.route_reply(msg, conv, reply, "platform-unbound", &store).await
    }

    /// `/start <token>` carve-out: verify the token, create or refresh
    /// the binding, and reply with a success confirmation.  Invalid or
    /// replayed tokens get a friendly error reply but **no** binding.
    async fn handle_start_command(
        &self,
        token: &str,
        msg: &InboundMessage,
        conv: &ConversationContext,
        hooks: &PlatformBotHooks,
        _registration: &ChannelRegistration,
    ) -> anyhow::Result<()> {
        // M5: verify the token's `bot_channel_id` claim matches the
        // current dispatcher's row id BEFORE consuming.  Mismatched
        // tokens are not "used" (their `jti` is not marked seen) so a
        // user who taps the wrong deep link can still redeem the link
        // through the right bot.
        //
        // verify() is non-consuming (no jti mark); consume() is
        // consuming.  Split the flow so the scope check happens before
        // consumption.
        let pre_claims = match hooks.start_token_signer.verify(token) {
            Ok(c) => c,
            Err(err) => {
                let text = match err {
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This onboarding link has expired. Mint a fresh one from the app's Settings → Connect Telegram page.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This onboarding link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
                return self.route_reply(msg, conv, reply, "platform-start-error", &store).await;
            }
        };
        if !self.start_token_scope_matches(&pre_claims) {
            let reply = HandlerReply {
                content: "This onboarding link was minted for a different bot. \
                     Open it through the bot whose Settings → Connect Telegram page produced it."
                    .to_string(),
                title: None,
                urgency: Urgency::Normal,
            };
            let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
            return self.route_reply(msg, conv, reply, "branded-start-wrong-bot", &store).await;
        }
        let claims = match hooks.start_token_signer.consume(
            token,
            CHAT_USER_BIND_SCOPE,
            hooks.start_token_seen.as_ref(),
        ) {
            Ok(claims) => claims,
            Err(err) => {
                let text = match err {
                    StartTokenError::Replayed => {
                        "This onboarding link has already been used. Mint a fresh one from the app's Settings → Connect Telegram page.".to_string()
                    }
                    StartTokenError::Invalid(m) if m.to_lowercase().contains("exp") => {
                        "This onboarding link has expired. Mint a fresh one from the app's Settings → Connect Telegram page.".to_string()
                    }
                    StartTokenError::Invalid(m) => {
                        format!("This onboarding link is invalid: {m}")
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
                return self.route_reply(msg, conv, reply, "platform-start-error", &store).await;
            }
        };

        // Persist the binding.
        let user_id = msg
            .platform_user_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("/start without platform_user_id"))?;
        let chat_id = &conv.conversation_id;
        let channel_type = msg.channel_type.as_str();
        hooks
            .bindings
            .upsert(
                channel_type,
                user_id,
                chat_id,
                &claims.tenant_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("binding upsert: {e}"))?;

        let reply = HandlerReply {
            content: "You're connected. Send a message any time and I'll forward it to your Agent Harbor agent.".to_string(),
            title: None,
            urgency: Urgency::Normal,
        };
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);
        self.route_reply(msg, conv, reply, "platform-start-ok", &store).await
    }

    /// M7 Slice 1: group-chat dispatch path.
    ///
    /// Looks up the room in `chat_room_bindings`:
    /// - When found and active, routes the inbound to the bound
    ///   workspace's agent.  For Slice 1, EVERY inbound in a bound room
    ///   is dispatched — the attention model (buffer vs. invoke split)
    ///   lands in Slice 2.
    /// - When not found, checks for `/connect <token>` (Flow A) which
    ///   creates the binding.  Any other content in an unbound room is
    ///   silently ignored at Slice 1; Slice 2 adds the buffer-to-
    ///   channel_messages path.
    async fn handle_group_inbound(
        &self,
        msg: InboundMessage,
        conv: ConversationContext,
        hooks: PlatformBotHooks,
        registration: ChannelRegistration,
    ) -> anyhow::Result<()> {
        let Some(room_store) = hooks.room_bindings.clone() else {
            // No room-binding store wired up — the dispatcher cannot
            // route group inbound, so silently drop.  Operator
            // misconfiguration; surfaces in logs.
            warn!(
                channel = %msg.channel_type,
                "group inbound but no ChatRoomBindingStore configured; dropping"
            );
            return Ok(());
        };

        let channel_type = msg.channel_type.as_str();
        let platform_chat_id = conv.conversation_id.as_str();

        let existing = room_store
            .get_active(channel_type, platform_chat_id)
            .await
            .map_err(|e| anyhow::anyhow!("room binding lookup: {e}"))?
            .filter(|b| b.is_active());

        if let Some(binding) = existing {
            // Bound room: route to the workspace's tenant.
            let target_tenant =
                TenantContext::new(TenantId::new(&binding.tenant_id).map_err(|e| {
                    anyhow::anyhow!(
                        "invalid tenant_id in room binding row {} (channel={}, chat={}): {e}",
                        binding.id,
                        binding.channel_type,
                        binding.platform_chat_id,
                    )
                })?);
            return self.dispatch_to_handler(msg, conv, registration, target_tenant).await;
        }

        // Unbound room: only `/connect <token>` is meaningful for now.
        if let Some(token) = parse_connect_command(&msg.content) {
            return self.handle_connect_command(token, &msg, &conv, &hooks, &room_store).await;
        }

        // Slice 1: silently ignore non-binding messages in an unbound
        // room.  Slice 2 will buffer them to channel_messages so the
        // first agent invocation gets the recent context.
        debug!(
            channel = %msg.channel_type,
            chat = %conv.conversation_id,
            "ignoring inbound in unbound group room (Slice 1)"
        );
        Ok(())
    }

    /// M7 Slice 1: `/connect <token>` (Flow A) — validate the JWT, re-
    /// check that `claims.ah_user_id` still has access to
    /// `claims.workspace_id`, and insert a `chat_room_bindings` row.
    ///
    /// On access-revoked (the authorization invariant), the JTI is NOT
    /// marked seen — the user can retry once access is restored.  See
    /// `External-Conversation-Routing.md` §"Authorization invariant".
    async fn handle_connect_command(
        &self,
        token: &str,
        msg: &InboundMessage,
        conv: &ConversationContext,
        hooks: &PlatformBotHooks,
        room_store: &Arc<ChatRoomBindingStore>,
    ) -> anyhow::Result<()> {
        let store = ChannelMessageStore::new(self.db.pool(), &self.tenant);

        // Verify (non-consuming) so the access check happens BEFORE the
        // JTI is marked seen.  Bad signature / expired / scope-mismatch
        // tokens get a friendly error reply.
        let pre_claims = match hooks.start_token_signer.verify(token) {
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
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                return self.route_reply(msg, conv, reply, "room-connect-error", &store).await;
            }
        };

        // Enforce the room-bind scope + workspace_id presence invariant
        // at the claims layer.  We can't call `consume(scope=...)` yet
        // because we want to defer the JTI mark to AFTER the access
        // check.
        let workspace_id = match pre_claims.require_room_bind() {
            Ok(ws) => ws.to_string(),
            Err(err) => {
                let text = match err {
                    StartTokenError::ScopeMismatch { .. } => {
                        "This link isn't a room-connect token. Mint a fresh one from the workspace's Chat rooms settings.".to_string()
                    }
                    other => format!("Couldn't activate this link: {other}"),
                };
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                return self.route_reply(msg, conv, reply, "room-connect-error", &store).await;
            }
        };

        // Authorization invariant: re-check that the user named in the
        // JWT still has access to the named workspace.  If not, refuse
        // the binding and (critically) do NOT mark the JTI seen — the
        // user can retry once their access is restored before the token
        // expires.
        let access_checker: Arc<dyn WorkspaceAccessCheck> = hooks
            .workspace_access
            .clone()
            .unwrap_or_else(|| Arc::new(AllowAllAccess) as Arc<dyn WorkspaceAccessCheck>);
        let allowed = access_checker
            .has_access(&pre_claims.tenant_id, &workspace_id, &pre_claims.ah_user_id)
            .await
            .map_err(|e| anyhow::anyhow!("workspace access check: {e}"))?;
        if !allowed {
            let reply = HandlerReply {
                content: format!(
                    "You no longer have access to workspace `{workspace_id}`. \
                     Ask a workspace admin to restore your access and try again."
                ),
                title: None,
                urgency: Urgency::Normal,
            };
            return self.route_reply(msg, conv, reply, "room-connect-access-revoked", &store).await;
        }

        // Consume the token (this is where the JTI gets marked seen).
        // The scope check inside `consume` is a defense-in-depth match
        // against `require_room_bind` above.
        let claims = match hooks.start_token_signer.consume(
            token,
            CHAT_ROOM_BIND_SCOPE,
            hooks.start_token_seen.as_ref(),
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
                let reply = HandlerReply {
                    content: text,
                    title: None,
                    urgency: Urgency::Normal,
                };
                return self.route_reply(msg, conv, reply, "room-connect-error", &store).await;
            }
        };

        // Persist the binding.
        let channel_type = msg.channel_type.as_str();
        let platform_chat_id = conv.conversation_id.as_str();
        room_store
            .upsert(
                channel_type,
                platform_chat_id,
                &claims.tenant_id,
                &workspace_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("room binding upsert: {e}"))?;

        let reply = HandlerReply {
            content: format!("Connected to workspace `{workspace_id}`."),
            title: None,
            urgency: Urgency::Normal,
        };
        self.route_reply(msg, conv, reply, "room-connect-ok", &store).await
    }

    /// Look up the channel registration that matches this inbound message.
    ///
    /// Authorization gate: the inbound `conversation_id` must equal the
    /// `chat_id` recorded at registration time.  This prevents any third
    /// party who discovers the bot from triggering the dispatcher.
    fn matching_registration(
        &self,
        msg: &InboundMessage,
        conv: &ConversationContext,
    ) -> Option<ChannelRegistration> {
        let reg = self.registry.channels.get(&msg.channel_type)?;
        let expected_chat = reg.config.get("chat_id")?;
        if expected_chat != &conv.conversation_id {
            return None;
        }
        Some(reg.clone())
    }

    /// Resolve which session id to attach this message to.
    ///
    /// If the most recent message for the conversation is within
    /// `idle_window`, reuse its session id.  Otherwise mint a new one.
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

        // Either no history, the gap exceeds the idle window, or the prior
        // row has no session id (legacy data).  Mint a fresh session id and
        // backfill: existing rows in this conversation keep their old
        // session_id, but any future messages within the new window will
        // glue onto this one.
        Ok(format!("chat-{}", uuid::Uuid::new_v4()))
    }
}

/// Build a [`ChannelInboundDispatcher`] from an [`AppState`]-like set of
/// dependencies.  Returns `None` when there are no channel registrations
/// (no point starting the dispatcher).
pub fn dispatcher_from_state(
    db: Arc<Database>,
    router: Arc<ChannelRouter>,
    registry: ChannelRegistry,
    tenant: TenantContext,
    handler: Arc<dyn MessageHandler>,
) -> Option<ChannelInboundDispatcher> {
    if registry.channels.is_empty() {
        return None;
    }
    Some(ChannelInboundDispatcher::new(
        db, router, registry, tenant, handler,
    ))
}

/// Test helper exposed for unit-test convenience: a `MessageHandler` whose
/// behaviour is driven by a script of pre-canned replies.
pub mod test_handler {
    use super::*;
    use std::sync::Mutex;
    use tokio::sync::mpsc as tokio_mpsc;

    /// Records every inbound message it sees and replies with the next
    /// pre-queued [`HandlerReply`].
    pub struct ScriptedHandler {
        replies: Mutex<std::collections::VecDeque<Option<HandlerReply>>>,
        seen_tx: tokio_mpsc::UnboundedSender<(InboundMessage, HandlerContext)>,
    }

    impl ScriptedHandler {
        pub fn new(
            replies: impl IntoIterator<Item = Option<HandlerReply>>,
        ) -> (
            Arc<Self>,
            tokio_mpsc::UnboundedReceiver<(InboundMessage, HandlerContext)>,
        ) {
            let (tx, rx) = tokio_mpsc::unbounded_channel();
            let handler = Arc::new(Self {
                replies: Mutex::new(replies.into_iter().collect()),
                seen_tx: tx,
            });
            (handler, rx)
        }
    }

    #[async_trait::async_trait]
    impl MessageHandler for ScriptedHandler {
        async fn handle(
            &self,
            message: &InboundMessage,
            ctx: &HandlerContext,
        ) -> anyhow::Result<Option<HandlerReply>> {
            let _ = self.seen_tx.send((message.clone(), ctx.clone()));
            Ok(self.replies.lock().unwrap().pop_front().flatten())
        }
    }

    /// Drain-and-collect helper: wait briefly for the dispatcher to put one
    /// item on `rx`, returning `None` on timeout.
    pub async fn next_seen(
        rx: &mut tokio_mpsc::UnboundedReceiver<(InboundMessage, HandlerContext)>,
        timeout: Duration,
    ) -> Option<(InboundMessage, HandlerContext)> {
        tokio::time::timeout(timeout, rx.recv()).await.ok().flatten()
    }
}
