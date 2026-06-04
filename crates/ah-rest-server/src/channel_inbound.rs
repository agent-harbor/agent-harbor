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

use ah_bot_manager::{ChatBindingStore, JtiSeenSet, StartTokenError, StartTokenSigner};
use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{
    ChannelMessage, ChannelRouter, ConversationContext, InboundMessage, MessageId, Urgency,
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

/// Reply text shown to an unbound Telegram user who DMs the platform bot.
///
/// Hard-coded text rather than a config string: M2 is a single shared bot,
/// the app URL is fixed per-deployment, and tests assert on a stable
/// substring (`"Connect Telegram"`) — see `dispatcher_replies_with_link_hint_for_unbound_user`.
pub const TELEGRAM_LINK_HINT_TEMPLATE: &str = "Hi! This bot needs to be linked to your Agent Harbor account first. \
Open your app and go to Settings → Connect Telegram to mint a one-time link.";

/// Hooks the dispatcher needs to honor M2's deep-link onboarding flow on
/// the shared platform bot.  Bundled together so the constructor stays
/// readable.
#[derive(Clone)]
pub struct PlatformBotHooks {
    /// Tenant-agnostic store of `(channel_type, platform_user_id) →
    /// tenant/user` bindings.  M6 renamed from `TelegramBindingStore`
    /// to support every chat network.
    pub bindings: Arc<ChatBindingStore>,
    /// Start-token signer for verifying `/start <token>` payloads.
    pub start_token_signer: Arc<StartTokenSigner>,
    /// Persistent JTI seen-set so replays are caught across restarts.
    pub start_token_seen: Arc<dyn JtiSeenSet>,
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
    let trimmed = content.trim();
    let after = trimmed.strip_prefix("/start")?;
    // The character immediately after `/start` must be either:
    // - end of string (then there's no token)
    // - ASCII whitespace (canonical `/start <token>`)
    // - `@` (mention form `/start@BotName ...`)
    // Anything else means this isn't the `/start` command (e.g.
    // `/starting`).
    let first = after.chars().next();
    let rest = match first {
        None => return None,
        Some(c) if c.is_whitespace() => after,
        Some('@') => {
            // Skip the bot mention up to the next whitespace.
            match after.find(char::is_whitespace) {
                Some(idx) => &after[idx..],
                None => "",
            }
        }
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
