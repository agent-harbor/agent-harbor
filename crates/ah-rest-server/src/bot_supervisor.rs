// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M3 per-bot worker factory and supervisor wiring.
//!
//! Glues the transport-agnostic [`ah_bot_manager::BotSupervisor`] to the
//! ah-rest-server inbound dispatcher.  Each per-bot worker:
//!
//! 1. Loads its row's bot token (when present) via
//!    [`ChannelStore::reveal_token`].
//! 2. Builds a [`TelegramChannel`] from the row.
//! 3. Wraps it in a single-bot [`ChannelRouter`] alongside the legacy
//!    [`CliChannel`] fallback.
//! 4. Constructs a tenant-scoped [`ChannelInboundDispatcher`] with the
//!    M2 platform-bot hooks installed when the row's purpose marker
//!    says so.
//! 5. Drives a polling loop against [`TelegramApiClient::get_updates`],
//!    converting each [`Update`] into an [`InboundMessage`] and feeding
//!    it to the dispatcher via `handle_one`.
//!
//! The polling loop owns the **token-conflict guard** (M3 deliverable):
//! when `get_updates` returns [`TelegramApiError::Conflict`], the worker
//! calls `ChannelStore::set_last_error` + `update(status=errored)` on
//! its row and exits cleanly.  The supervisor's `StatusChanged → errored`
//! event then drops the worker's [`AbortHandle`].

use ah_bot_manager::{
    BotWorkerFactory, ChannelStore, ChannelUpdate, SupervisorChannelRow, TelegramApiClient,
    TelegramApiError, Update, WebhookInboxRegistry,
};
use ah_core::channel_registry::{ChannelRegistration, ChannelRegistry};
use ah_core::communication::{ChannelRouter, CliChannel, CommunicationChannel};
use ah_core::telegram_channel::TelegramChannel;
use ah_local_db::{Database, TenantContext, TenantId};
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::channel_inbound::{
    AbortOnDrop, AckHandler, ChannelInboundDispatcher, MessageHandler, PlatformBotHooks,
};

/// Closure that maps a [`SupervisorChannelRow`] to a per-bot Telegram API
/// client.  Used by tests to give each bot its own
/// [`ah_bot_manager::MockTelegramApiClient`].
pub type PerRowTelegramApiFactory =
    Arc<dyn Fn(&SupervisorChannelRow) -> Arc<dyn TelegramApiClient> + Send + Sync>;

/// Per-bot worker factory used by the production supervisor.
///
/// Carries every dependency a per-bot worker needs: the DB-backed store
/// (for `reveal_token` + `set_last_error`), the platform bot hooks (M2),
/// the message-handler factory (M2 RealAgent / scripted), and the
/// optional platform-bot API client override (M2 mock injection).
#[derive(Clone)]
pub struct DispatcherBotFactory {
    /// Shared database for the dispatcher's ChannelMessageStore inserts.
    pub db: Arc<Database>,
    /// DB-backed channel registry (used for reveal_token + set_last_error).
    pub store: Arc<dyn ChannelStore>,
    /// M2 platform-bot hooks.  Per-worker, the dispatcher installs them
    /// only when the row's `purpose = "platform"`.
    pub platform_hooks: Option<PlatformBotHooks>,
    /// Factory that materialises a [`MessageHandler`] for a row.
    ///
    /// Production uses conversation dispatch (or a fallback
    /// [`AckHandler`]); tests inject a scripted handler.
    pub handler_factory: Arc<dyn HandlerFactory>,
    /// Override for the Telegram API client used by each worker.
    ///
    /// When `Some`, every per-bot worker shares the same client (used by
    /// tests with a single [`ah_bot_manager::MockTelegramApiClient`] and
    /// by the M2 platform-bot path that wires one mock for the shared
    /// bot).  When `None`, each worker builds its own
    /// [`ah_bot_manager::RealTelegramApiClient`] from the row's token.
    pub telegram_api_override: Option<Arc<dyn TelegramApiClient>>,
    /// Override for the Telegram API client per channel row.
    ///
    /// Tests use this to give each row its own
    /// [`ah_bot_manager::MockTelegramApiClient`] so the supervisor-
    /// isolates-two-bots test can assert outbound traffic lands on the
    /// right mock.  Takes precedence over [`Self::telegram_api_override`].
    pub telegram_api_per_row: Option<PerRowTelegramApiFactory>,
    /// The server conversation dispatch creates tasks on (WA5); `None`
    /// leaves a row that asks for conversation dispatch on [`AckHandler`].
    pub conversation_state: Option<crate::state::AppState>,
    /// M4 webhook inbox registry.  Each spawned worker registers its
    /// inbox sender here so the webhook handler can deliver inbound
    /// updates to the correct per-bot dispatcher.
    pub webhook_inboxes: Arc<WebhookInboxRegistry>,
}

/// What a per-bot worker processes its row's inbound messages with.
pub enum WorkerHandler {
    /// A message handler that replies synchronously ([`AckHandler`], a
    /// test's scripted handler).
    Handler(Arc<dyn MessageHandler>),
    /// Conversation dispatch (WA5): every message becomes a task through
    /// admission, and the replies are delivered in order beside the
    /// polling loop (`crate::conversation_dispatch`).
    ConversationTasks,
}

/// Factory for the dispatcher's per-row handler.
///
/// Production uses conversation dispatch for a row that names an agent or an
/// execution profile (and falls back to [`AckHandler`]); tests inject a
/// single shared scripted handler that ignores the row entirely.
pub trait HandlerFactory: Send + Sync {
    /// Choose the handler for the supplied row.
    fn build(&self, row: &SupervisorChannelRow) -> WorkerHandler;
}

/// Default handler factory: conversation dispatch when the row names an
/// agent (`agent` column) or an execution profile (its `execution_profile`
/// configuration key), [`AckHandler`] otherwise.
pub struct DefaultHandlerFactory;

impl HandlerFactory for DefaultHandlerFactory {
    fn build(&self, row: &SupervisorChannelRow) -> WorkerHandler {
        let profile = row
            .config
            .get(crate::conversation_dispatch::EXECUTION_PROFILE_KEY)
            .is_some_and(|value| !value.trim().is_empty());
        if row.agent.is_some() || profile {
            WorkerHandler::ConversationTasks
        } else {
            WorkerHandler::Handler(Arc::new(AckHandler))
        }
    }
}

/// Test-only handler factory that returns a single shared handler.
pub struct StaticHandlerFactory(pub Arc<dyn MessageHandler>);

impl HandlerFactory for StaticHandlerFactory {
    fn build(&self, _row: &SupervisorChannelRow) -> WorkerHandler {
        WorkerHandler::Handler(self.0.clone())
    }
}

#[async_trait]
impl BotWorkerFactory for DispatcherBotFactory {
    async fn spawn(&self, row: SupervisorChannelRow) -> JoinHandle<()> {
        let factory = self.clone();
        tokio::spawn(async move {
            if let Err(err) = run_bot_worker(factory, row).await {
                tracing::warn!(error = %err, "per-bot worker exited with error");
            }
        })
    }
}

/// Run one per-bot worker until cancelled or until a fatal error
/// (e.g. token conflict) flips the row to `errored`.
async fn run_bot_worker(
    factory: DispatcherBotFactory,
    row: SupervisorChannelRow,
) -> anyhow::Result<()> {
    let tenant_ctx = TenantContext::new(
        TenantId::new(&row.org_id)
            .map_err(|e| anyhow::anyhow!("invalid org_id in row {}: {e}", row.id))?,
    );

    // M4 defense-in-depth: refuse to start a long-poll worker for a
    // production-tagged row unless the operator explicitly opted in via
    // AH_ALLOW_PROD_LONGPOLL=1.  This prevents a developer's `cargo run`
    // from pulling production traffic out from under the live deployment.
    if row.production && row.transport == "long_poll" && !prod_longpoll_allowed() {
        let reason = "long_poll disabled in this environment for production-tagged row \
            (set AH_ALLOW_PROD_LONGPOLL=1 to override)"
            .to_string();
        tracing::warn!(
            channel_id = %row.id,
            "refusing to start production long_poll worker: {reason}"
        );
        if let Err(e) = factory.store.set_last_error(&tenant_ctx, &row.id, &reason).await {
            tracing::warn!(
                channel_id = %row.id,
                error = %e,
                "set_last_error failed during production long_poll refusal"
            );
        }
        if let Err(e) = factory
            .store
            .update(
                &tenant_ctx,
                &row.id,
                &ChannelUpdate {
                    status: Some("errored".to_string()),
                    ..Default::default()
                },
            )
            .await
        {
            tracing::warn!(
                channel_id = %row.id,
                error = %e,
                "update(status=errored) failed during production long_poll refusal"
            );
        }
        return Ok(());
    }

    // Resolve the per-row Telegram API client.
    let api = resolve_api_client(&factory, &row, &tenant_ctx).await?;

    // Each worker has its own dispatcher + router pair (single-bot view).
    let chat_id = row.chat_id.clone().unwrap_or_default();
    let telegram_channel = TelegramChannel::from_api(api.clone(), chat_id);
    let mut channels: Vec<Box<dyn CommunicationChannel>> =
        vec![Box::new(CliChannel), Box::new(telegram_channel)];
    // IMPORTANT: We do NOT call `enable_inbound()` on the TelegramChannel
    // here.  The supervisor's per-bot worker drives its own polling loop
    // (below) against `TelegramApiClient::get_updates` so it can observe
    // the M3 `Conflict` variant directly and react to HTTP 409.  Letting
    // `TelegramChannel` start its internal long-poll would race the
    // worker's loop for the same `getUpdates` cursor and deliver the
    // inbound message to an unconsumed mpsc — the dispatcher would never
    // see it and no outbound reply would be sent.  Outbound routing via
    // `route_to_channel` doesn't need `enable_inbound`; only the polling
    // side does.
    let router = Arc::new(ChannelRouter::new(std::mem::take(&mut channels)));

    // Build the registry snapshot the dispatcher needs.
    let mut registry = ChannelRegistry::default();
    registry.channels.insert(row.channel_type.clone(), build_registration(&row));

    let choice = factory.handler_factory.build(&row);
    let handler: Arc<dyn MessageHandler> = match &choice {
        WorkerHandler::Handler(handler) => handler.clone(),
        WorkerHandler::ConversationTasks => Arc::new(AckHandler),
    };
    let mut dispatcher = ChannelInboundDispatcher::new(
        factory.db.clone(),
        router,
        registry,
        tenant_ctx.clone(),
        handler,
    );
    if matches!(choice, WorkerHandler::ConversationTasks) {
        match factory.conversation_state.clone() {
            Some(state) => dispatcher = dispatcher.with_conversation_dispatch(state),
            None => tracing::warn!(
                channel_id = %row.id,
                "conversation dispatch needs the server state; this worker acknowledges messages"
            ),
        }
    }
    let is_platform_row = row.purpose.as_deref() == Some("platform");
    if is_platform_row {
        dispatcher = dispatcher.with_platform_purpose(row.channel_type.clone());
        if let Some(hooks) = factory.platform_hooks.clone() {
            dispatcher = dispatcher.with_platform_hooks(hooks);
        }
    } else if row.chat_id.is_none() {
        // M5: branded bots that operate in deep-link mode use the same
        // `/start <token>` flow as the platform bot, with tokens
        // scoped to their tenant via the `bot_channel_id` claim.
        // Install the platform hooks (the signer + jti seen-set are
        // tenant-agnostic primitives) and tag the dispatcher with the
        // row id so the scope check fires.
        //
        // Legacy M0/M1 rows that carry a static `chat_id` keep the
        // chat-id-gated behavior — they predate the deep-link flow and
        // their on-prem deployments pair the bot with one chat via
        // operator-side configuration.  Branded bots in the M5 sense
        // leave `chat_id` NULL at provisioning time and bind users
        // dynamically through the deep link.
        if let Some(hooks) = factory.platform_hooks.clone() {
            dispatcher = dispatcher
                .with_platform_purpose(row.channel_type.clone())
                .with_platform_hooks(hooks)
                .with_bot_channel_id(row.id.clone());
        }
    }

    tracing::info!(
        channel_id = %row.id,
        channel_type = %row.channel_type,
        org_id = %row.org_id,
        platform = is_platform_row,
        transport = %row.transport,
        "per-bot worker started"
    );

    // Conversation dispatch delivers its replies beside the polling loop for
    // as long as the worker runs; the guard aborts it when the worker exits
    // (a supervisor abort drops the worker future, and the guard with it).
    let _delivery = dispatcher
        .conversation_delivery()
        .map(|delivery| AbortOnDrop(tokio::spawn(delivery.run())));

    // M4: every worker — long_poll OR webhook — owns an inbox mpsc
    // registered in the [`WebhookInboxRegistry`].  This way the
    // webhook handler can deliver inbound updates to the right
    // dispatcher without per-tenant fan-out logic.
    let (inbox_tx, mut inbox_rx) = mpsc::channel::<Update>(64);
    factory.webhook_inboxes.register(&row.id, inbox_tx).await;

    // Drop guard so the inbox is deregistered no matter how we exit
    // (early return, panic, abort).
    struct InboxGuard {
        registry: Arc<WebhookInboxRegistry>,
        channel_id: String,
    }
    impl Drop for InboxGuard {
        fn drop(&mut self) {
            let registry = self.registry.clone();
            let channel_id = self.channel_id.clone();
            // Best-effort deregister.  Spawn so we don't need to await
            // inside Drop.
            tokio::spawn(async move {
                registry.unregister(&channel_id).await;
            });
        }
    }
    let _inbox_guard = InboxGuard {
        registry: factory.webhook_inboxes.clone(),
        channel_id: row.id.clone(),
    };

    match row.transport.as_str() {
        "webhook" => {
            // Webhook transport: do NOT spawn a getUpdates loop.  The
            // worker simply drains the inbox the webhook handler feeds.
            while let Some(update) = inbox_rx.recv().await {
                if let Some(msg) = TelegramChannel::update_to_inbound(&update) {
                    if let Err(err) = dispatcher.handle_one(msg).await {
                        tracing::warn!(
                            channel_id = %row.id,
                            error = %err,
                            "dispatcher handle_one error (webhook path)"
                        );
                    }
                }
            }
            Ok(())
        }
        _ => {
            // long_poll (default): the supervisor implements transport
            // flips by abort-then-respawn, so the long_poll worker does
            // not also drain the webhook inbox.  Holding the receiver
            // keeps the registered sender alive until the worker
            // exits; the inbox guard's Drop tears the registration down.
            let _inbox_rx_hold = inbox_rx;
            run_long_poll_loop(
                factory.clone(),
                api,
                row.clone(),
                tenant_ctx.clone(),
                &mut dispatcher,
            )
            .await
        }
    }
}

/// Returns whether the operator opted into running long-poll workers
/// against production-tagged rows by setting `AH_ALLOW_PROD_LONGPOLL=1`.
fn prod_longpoll_allowed() -> bool {
    std::env::var("AH_ALLOW_PROD_LONGPOLL").map(|v| v == "1").unwrap_or(false)
}

async fn run_long_poll_loop(
    factory: DispatcherBotFactory,
    api: Arc<dyn TelegramApiClient>,
    row: SupervisorChannelRow,
    tenant_ctx: TenantContext,
    dispatcher: &mut crate::channel_inbound::ChannelInboundDispatcher,
) -> anyhow::Result<()> {
    let mut offset: i64 = 0;
    loop {
        match api.get_updates(offset, 30).await {
            Ok(updates) => {
                if let Some(last) = updates.last() {
                    offset = last.update_id + 1;
                }
                for update in updates {
                    if let Some(msg) = TelegramChannel::update_to_inbound(&update) {
                        if let Err(err) = dispatcher.handle_one(msg).await {
                            tracing::warn!(
                                channel_id = %row.id,
                                error = %err,
                                "dispatcher handle_one error"
                            );
                        }
                    }
                }
            }
            Err(TelegramApiError::Conflict(description)) => {
                // M3 token-conflict guard.  Another long-poll is running
                // for the same token (typically another supervisor
                // instance, or a leftover process from a prior deploy).
                // Flip the row to `errored` and exit cleanly so the
                // supervisor drops our abort handle.
                let reason = format!("Telegram getUpdates conflict: {description}");
                tracing::warn!(
                    channel_id = %row.id,
                    reason = %reason,
                    "per-bot worker hit Telegram 409 conflict; flipping row to errored"
                );
                if let Err(e) = factory.store.set_last_error(&tenant_ctx, &row.id, &reason).await {
                    tracing::warn!(
                        channel_id = %row.id,
                        error = %e,
                        "set_last_error failed during conflict handling"
                    );
                }
                if let Err(e) = factory
                    .store
                    .update(
                        &tenant_ctx,
                        &row.id,
                        &ChannelUpdate {
                            status: Some("errored".to_string()),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    tracing::warn!(
                        channel_id = %row.id,
                        error = %e,
                        "update(status=errored) failed during conflict handling"
                    );
                }
                return Ok(());
            }
            Err(err) => {
                tracing::warn!(
                    channel_id = %row.id,
                    error = %err,
                    "Telegram getUpdates error; backing off"
                );
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

async fn resolve_api_client(
    factory: &DispatcherBotFactory,
    row: &SupervisorChannelRow,
    tenant_ctx: &TenantContext,
) -> anyhow::Result<Arc<dyn TelegramApiClient>> {
    if let Some(per_row) = factory.telegram_api_per_row.as_ref() {
        return Ok(per_row(row));
    }
    if let Some(api) = factory.telegram_api_override.clone() {
        return Ok(api);
    }
    // Production path: build a RealTelegramApiClient from the row's token.
    let token = factory
        .store
        .reveal_token(tenant_ctx, &row.id)
        .await
        .map_err(|e| anyhow::anyhow!("reveal_token for {}: {e}", row.id))?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "channels row {} has no secret; cannot build TelegramApiClient",
                row.id
            )
        })?;
    let mut real = ah_bot_manager::RealTelegramApiClient::new(token);
    // Respect the AH_TELEGRAM_BASE_URL escape hatch used by the
    // chat_telegram_roundtrip integration test (and by any deployment
    // pointing at a non-default Bot API endpoint) so the worker can
    // exercise the same wire format against wiremock.
    if let Some(base_url) = row.config.get("base_url") {
        real = real.with_base_url(base_url.clone());
    } else if let Ok(env_base) = std::env::var("AH_TELEGRAM_BASE_URL") {
        if !env_base.is_empty() {
            real = real.with_base_url(env_base);
        }
    }
    Ok(Arc::new(real) as Arc<dyn TelegramApiClient>)
}

/// Build a [`SupervisorChannelRow`] from a [`ah_bot_manager::ChannelRecord`].
///
/// Helper used by REST handlers (M4 transport flip, M5 profile/commands/
/// privacy, M5 start-token issuance) that already loaded a row via
/// [`ah_bot_manager::ChannelStore::get`] and need to hand it to the
/// per-row API client resolver.
pub fn supervisor_row_for_handler(
    rec: &ah_bot_manager::ChannelRecord,
    channel_id: &str,
) -> SupervisorChannelRow {
    SupervisorChannelRow {
        id: channel_id.to_string(),
        // The per-row resolver indexes by row id, not tenant id.  Leaving
        // org_id empty matches the legacy `supervisor_row_from_record`
        // helper inside manager_channels.rs (private peer to this fn).
        org_id: String::new(),
        channel_type: rec.channel_type.clone(),
        chat_id: rec.chat_id.clone(),
        purpose: rec.purpose.clone(),
        status: rec.status.clone(),
        agent: rec.agent.clone(),
        workspace_path: rec.workspace_path.clone(),
        model: rec.model.clone(),
        config: rec.config.clone(),
        transport: rec.transport.clone(),
        webhook_secret: rec.webhook_secret.clone(),
        webhook_url: rec.webhook_url.clone(),
        production: rec.production,
    }
}

/// The registration a worker dispatches its row's messages under: the
/// row's configuration, its dedicated columns, and the row's identity
/// ([`crate::conversation_dispatch::CHANNEL_ROW_KEY`]), by which conversation
/// dispatch re-reads the row's current configuration at launch.
pub(crate) fn build_registration(row: &SupervisorChannelRow) -> ChannelRegistration {
    let mut config: HashMap<String, String> = row.config.clone();
    config.insert(
        crate::conversation_dispatch::CHANNEL_ROW_KEY.to_string(),
        row.id.clone(),
    );
    if let Some(chat_id) = row.chat_id.as_deref() {
        config.insert("chat_id".to_string(), chat_id.to_string());
    }
    if let Some(agent) = row.agent.as_deref() {
        config.insert("agent".to_string(), agent.to_string());
    }
    if let Some(workspace) = row.workspace_path.as_deref() {
        config.insert("workspace".to_string(), workspace.to_string());
    }
    if let Some(model) = row.model.as_deref() {
        config.insert("model".to_string(), model.to_string());
    }
    if let Some(purpose) = row.purpose.as_deref() {
        config.insert("purpose".to_string(), purpose.to_string());
    }
    ChannelRegistration {
        channel_type: row.channel_type.clone(),
        config,
        registered_at: chrono::Utc::now().to_rfc3339(),
    }
}
