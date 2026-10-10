// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel symmetry for feedback requests.
//!
//! `specs/Communication-Channels.md` § "Channel Symmetry": a feedback request
//! goes back on the channel its task arrived on. This module owns the three
//! steps of that rule on the server:
//!
//! 1. **Recording the origin.** A task records the channel it arrived on when
//!    it is created ([`task_origin_from_request`], [`record_task_origin`]); a
//!    feedback request copies its task's origin when *it* is created
//!    ([`resolve_feedback_origin`]). The origin is therefore a stored fact on
//!    the request. A request whose task has no recorded origin, and which
//!    names none itself, is refused rather than defaulted.
//! 2. **Delivering on that channel.** [`deliver`] compares what the request
//!    needs ([`ah_rest_api_contract::feedback_surface_needs`]) with what the
//!    origin channel can do ([`channel_capabilities`]). A channel that can
//!    serve the request gets it in full; one that cannot gets an announcement
//!    naming what is missing and linking to a surface that can serve it. The
//!    request is never flattened to fit the channel. Agent Harbor's own
//!    surfaces (launcher, tray, WebUI, CLI, REST API) read their deliveries
//!    from the per-channel feed (`GET /api/v1/feedback-deliveries`);
//!    third-party channels are sent to through the [`ChannelRouter`].
//! 3. **Retracting on withdrawal.** [`withdraw`] removes the delivery from
//!    whichever channel carried it -- the platform message is deleted where
//!    the platform allows it, a withdrawal notice is posted where it does not,
//!    and a surface feed reports the delivery as retracted -- and records the
//!    withdrawal and the retraction together.
//! 4. **Surviving a restart.** The request row is committed before it is
//!    delivered, so delivery is a durable state machine on the row
//!    (`pending` → `in_flight` → `done`, see
//!    [`FeedbackDeliveryPrecondition`]): a third-party send is claimed before
//!    it starts, and [`recover_undelivered`] -- run at startup and
//!    periodically -- delivers what a stopped server never attempted and
//!    settles what it was interrupted sending, without ever sending a
//!    request twice on a channel that cannot recognise a repeat.
//!
//! Delivery depends on the task's origin only, never on where the session
//! runs: a request raised by a session on another executor is delivered by
//! this server, on the channel the user started from, with a link to this
//! server's surface.

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_core::communication::{
    ChannelCapabilities, ChannelError, ChannelMessage, ChannelReceipt, ChannelRouter,
    ConversationContext, MessageId, Urgency, builtin_channel_capabilities,
};
use ah_local_db::{
    Database, FeedbackDeliveryPrecondition, FeedbackRequestRecord, FeedbackRequestStore, TaskId,
    TaskStore, TenantContext,
};
use ah_rest_api_contract::{
    ChannelCapability, ChannelOrigin, DerivedMockup, FeedbackAttachment, FeedbackChannelDelivery,
    FeedbackDeliveryMode, FeedbackDeliveryState, FeedbackOption, FeedbackRetraction,
    builtin_channel,
};
use std::sync::Arc;

/// `ChannelMessage::category` of a feedback delivery.
pub const FEEDBACK_REQUEST_CATEGORY: &str = "feedback_request";
/// `ChannelMessage::category` of a withdrawal notice.
pub const FEEDBACK_WITHDRAWN_CATEGORY: &str = "feedback_withdrawn";

/// What delivering, retracting and resolving a feedback request needs from the
/// server: its database, the channel store the tenant's connected channels are
/// built from, and the public origin links are minted against.
///
/// Narrower than [`AppState`] on purpose. The REST handlers build one from the
/// state; the executor holds one for the feedback relay of a provider-native
/// hand-off (`crate::feedback_relay`), which runs outside any request and must
/// deliver exactly as a request handler would, without owning the whole server
/// state (that would be a reference cycle: the state holds the executor).
#[derive(Clone)]
pub struct FeedbackDeliveryContext {
    db: Arc<Database>,
    channel_store: Arc<dyn ah_bot_manager::ChannelStore>,
    app_origin: String,
}

impl FeedbackDeliveryContext {
    /// A context over `db` and `channel_store`, minting links against the
    /// public origin `config` resolves to (`server_port` when the bound port is
    /// known, the configured bind port otherwise).
    pub fn new(
        db: Arc<Database>,
        channel_store: Arc<dyn ah_bot_manager::ChannelStore>,
        config: &crate::config::ServerConfig,
        server_port: Option<u16>,
    ) -> Self {
        let app_origin = ah_rest_api_contract::sharing::resolve_origins(
            config.public_base_url.as_deref(),
            config.sharing.share_base_url.as_deref(),
            server_port.unwrap_or_else(|| config.bind_addr.port()),
        )
        .map(|origins| origins.app_origin().as_str().to_string())
        .unwrap_or_default();
        Self {
            db,
            channel_store,
            app_origin,
        }
    }

    /// The context a request handler delivers through.
    pub fn from_state(state: &AppState) -> Self {
        Self::new(
            Arc::clone(&state.db),
            Arc::clone(&state.channel_store),
            &state.config,
            state.server_port,
        )
    }

    /// The database feedback requests live in.
    pub fn db(&self) -> &Database {
        self.db.as_ref()
    }

    /// The feedback-request store of `tenant` on this context's database.
    ///
    /// A request handler's database carries the platform's signed
    /// organization-context provider, and its store establishes that context
    /// in every transaction (forced row-level security admits only the
    /// signed organization's rows). The background-worker database a relay
    /// pass or a recovery sweep delivers on carries none: on a real-hosted
    /// deployment its login is the session delivery worker, which cannot sign
    /// a context and reaches `feedback_requests` through its own worker
    /// policy instead, exactly as every other worker store does. Its store is
    /// the pool-backed one, scoped to `tenant` by the `org_id` predicate of
    /// every statement. On SQLite the two are the same.
    pub fn feedback_store<'s>(&'s self, tenant: &'s TenantContext) -> FeedbackRequestStore<'s> {
        if self.db.has_tenant_transaction_context() {
            FeedbackRequestStore::for_database(self.db(), tenant)
        } else {
            FeedbackRequestStore::new(self.db.pool(), tenant)
        }
    }

    /// The task store of `tenant` on this context's database, chosen as
    /// [`Self::feedback_store`] chooses.
    pub fn task_store<'s>(&'s self, tenant: &'s TenantContext) -> TaskStore<'s> {
        if self.db.has_tenant_transaction_context() {
            TaskStore::for_database(self.db(), tenant)
        } else {
            TaskStore::new(self.db.pool(), tenant)
        }
    }
}

fn now_iso8601() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// The origin a new task records: the one the creating surface declared, or
/// `rest_api` when none was declared — the request then arrived on the REST
/// API channel, which is what the server records.
pub fn task_origin_from_request(declared: Option<&ChannelOrigin>) -> ServerResult<ChannelOrigin> {
    match declared {
        Some(origin) => {
            origin.validate().map_err(|reason| {
                ServerError::BadRequest(format!("invalid task origin: {reason}"))
            })?;
            Ok(origin.clone())
        }
        None => Ok(ChannelOrigin::surface(builtin_channel::REST_API)),
    }
}

/// Record `origin` on a freshly created task.
pub async fn record_task_origin(
    state: &AppState,
    tenant_ctx: &TenantContext,
    task_id: &str,
    origin: &ChannelOrigin,
) -> ServerResult<()> {
    let value = serde_json::to_value(origin)
        .map_err(|error| ServerError::Internal(format!("failed to encode task origin: {error}")))?;
    TaskStore::for_database(state.db.as_ref(), tenant_ctx)
        .set_origin(&TaskId(task_id.to_string()), &value)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to record task origin: {error}")))
}

/// The origin a new feedback request records.
///
/// An explicit origin on the request wins (it exists for tasks whose origin
/// was never recorded); otherwise the task's recorded origin is copied. With
/// neither, the request is refused: delivering it anywhere would be a guess,
/// and a guess is exactly how a question ends up where the user is not
/// looking.
pub async fn resolve_feedback_origin(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    task_id: &str,
    explicit: Option<&ChannelOrigin>,
) -> ServerResult<ChannelOrigin> {
    let tasks = ctx.task_store(tenant_ctx);
    let task = TaskId(task_id.to_string());
    // A request for a task this tenant does not have is a 404, not a missing
    // origin: the task, not its channel, is what is absent.
    if tasks
        .get(&task)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to read task: {error}")))?
        .is_none()
    {
        return Err(ServerError::TaskNotFound(task_id.to_string()));
    }
    if let Some(origin) = explicit {
        origin
            .validate()
            .map_err(|reason| ServerError::BadRequest(format!("invalid origin: {reason}")))?;
        return Ok(origin.clone());
    }
    let recorded = tasks
        .origin(&task)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to read task origin: {error}")))?;
    let Some(recorded) = recorded else {
        return Err(ServerError::BadRequest(format!(
            "task '{task_id}' has no recorded origin channel, so the feedback request has nowhere \
             to return to. Feedback requests are delivered on the channel their task arrived on \
             and are not defaulted to another; pass an explicit \"origin\" to choose one"
        )));
    };
    let origin: ChannelOrigin = serde_json::from_value(recorded).map_err(|error| {
        ServerError::Internal(format!(
            "task '{task_id}' has an unreadable origin: {error}"
        ))
    })?;
    Ok(origin)
}

/// Capabilities of `channel`: Agent Harbor's own surfaces from the built-in
/// model, third-party channels from the connected channel in the router.
/// `None` when the channel is neither built in nor connected.
pub fn channel_capabilities(router: &ChannelRouter, channel: &str) -> Option<ChannelCapabilities> {
    builtin_channel_capabilities(channel).or_else(|| router.capabilities_of(channel))
}

/// The third-party channels the tenant has connected, built from the channel
/// store for this request.
///
/// Never the server-wide `AppState::channel_router`: that is a startup
/// snapshot across every tenant (last write wins per channel type), so
/// delivering through it would send one tenant's request through another
/// tenant's bot and would miss a channel connected after startup. This is the
/// same tenant-scoped construction `send_notification` and the channel test
/// endpoint use.
async fn tenant_router(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
) -> Arc<ChannelRouter> {
    crate::dependencies::build_tenant_channel_router_from_store(
        ctx.channel_store.as_ref(),
        tenant_ctx,
    )
    .await
}

/// Whether `channel` is one of Agent Harbor's own surfaces, which read their
/// deliveries from the per-channel feed.
pub fn is_surface_channel(channel: &str) -> bool {
    builtin_channel_capabilities(channel).is_some()
}

/// A surface that serves a request in full: the Agent Harbor app / WebUI task
/// page, focused on the request. Absolute against this server's public origin,
/// so the link works wherever the announcement is read.
pub fn feedback_link(ctx: &FeedbackDeliveryContext, task_id: &str, feedback_id: &str) -> String {
    format!(
        "{}/tasks/{}?feedback={}",
        ctx.app_origin,
        urlencoding::encode(task_id),
        urlencoding::encode(feedback_id)
    )
}

fn conversation_for(origin: &ChannelOrigin) -> Option<ConversationContext> {
    if origin.conversation_id.is_none() && origin.thread_id.is_none() {
        return None;
    }
    Some(ConversationContext {
        conversation_id: origin.conversation_id.clone().unwrap_or_default(),
        thread_id: origin.thread_id.clone(),
        channel_type: origin.channel.clone(),
        reply_to: None,
        chat_kind: None,
    })
}

/// The text a third-party channel carries for a delivery.
///
/// An announcement says plainly what the request needs that this channel
/// cannot show, and links to where it can be answered; it does not
/// reproduce a reduced version of the request. A request about a mockup
/// derived from the user's own product carries the mockup's disclaimer
/// right under the question, on every channel and in either mode, so the
/// user meets the mockup already knowing it is one (Design-First M4).
fn delivery_text(
    question: &str,
    delivery: &FeedbackChannelDelivery,
    derived: Option<DerivedMockup>,
) -> String {
    let disclaimer = derived
        .map(|derived| format!("\n\n{}", derived.disclaimer()))
        .unwrap_or_default();
    match delivery.mode {
        FeedbackDeliveryMode::Request => {
            format!(
                "{question}{disclaimer}\n\nAnswer here or open: {}",
                delivery.link
            )
        }
        FeedbackDeliveryMode::Announcement => {
            let missing: Vec<&str> =
                delivery.unmet.iter().map(|capability| capability.describe()).collect();
            format!(
                "{question}{disclaimer}\n\nThis request needs {}, which this channel cannot show. \
                 Answer it here: {}",
                missing.join(", "),
                delivery.link
            )
        }
    }
}

/// The derived-mockup marker a stored request's attachments call for (any
/// attachment of the request or of one of its options), read from the
/// recorded row. See [`ah_rest_api_contract::feedback_derived_mockup`].
///
/// The row was written through the contract types, so it parses; a row that
/// does not is treated as carrying no attachments, exactly as reading the
/// request back does, and therefore shows no mockup to disclaim.
pub fn recorded_derived_mockup(record: &FeedbackRequestRecord) -> Option<DerivedMockup> {
    let attachments = record
        .attachments
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<FeedbackAttachment>>(value.clone()).ok());
    let options = record
        .options
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<FeedbackOption>>(value.clone()).ok());
    ah_rest_api_contract::feedback_derived_mockup(attachments.as_deref(), options.as_deref())
}

/// Run a synchronous [`ChannelRouter`] operation off the async workers.
///
/// Channel transports are synchronous (`CommunicationChannel` predates async
/// traits) and block on their HTTP call internally, which must not happen on
/// a runtime worker thread.
async fn with_router<T: Send + 'static>(
    router: Arc<ChannelRouter>,
    operation: impl FnOnce(&ChannelRouter) -> Result<T, ChannelError> + Send + 'static,
) -> Result<T, ChannelError> {
    tokio::task::spawn_blocking(move || operation(&router))
        .await
        .map_err(|error| ChannelError::Other(format!("channel task failed: {error}")))?
}

fn encode_delivery(delivery: &FeedbackChannelDelivery) -> ServerResult<serde_json::Value> {
    serde_json::to_value(delivery)
        .map_err(|error| ServerError::Internal(format!("failed to encode delivery: {error}")))
}

/// Parse the delivery recorded on a request.
pub fn recorded_delivery(record: &FeedbackRequestRecord) -> Option<FeedbackChannelDelivery> {
    record
        .channel_delivery
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

/// Parse the origin recorded on a request.
pub fn recorded_origin(record: &FeedbackRequestRecord) -> Option<ChannelOrigin> {
    record
        .origin
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
}

/// How long a deliverer's claim on a third-party send lasts, in database
/// time. Far longer than a chat platform's send takes, so a claim expires only
/// when its deliverer died (or hung) between claiming and recording the
/// outcome; an expired claim is then an interruption whose outcome is unknown.
pub const FEEDBACK_DELIVERY_LEASE_SECS: i64 = 600;

/// How old a never-attempted request must be before a recovery sweep delivers
/// it. A younger one belongs to the handler (or relay pass) that is creating it
/// right now, which delivers it itself; the sweep is for requests whose
/// creator died. Either way the claim makes a race harmless -- this only keeps
/// the sweep from routinely beating the creator to it.
pub const FEEDBACK_DELIVERY_RECOVERY_GRACE_SECS: i64 = 30;

/// How often the recovery sweep runs after the one at startup.
pub const FEEDBACK_DELIVERY_RECOVERY_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(30);

/// Most requests one sweep pass takes on; the rest wait for the next pass.
const FEEDBACK_DELIVERY_RECOVERY_BATCH: i64 = 100;

/// The idempotency key of delivering request `feedback_id` on `channel`,
/// carried as the channel message id. Stable across attempts, so a channel
/// whose sends are idempotent ([`ChannelRouter::sends_idempotently`])
/// recognises a re-send after an interrupted attempt as the same message.
fn delivery_message_id(feedback_id: &str, channel: &str) -> MessageId {
    MessageId(format!("ah-feedback:{feedback_id}:{channel}"))
}

/// What delivering a request on its origin channel amounts to, before
/// anything is sent: the delivery to record, and the tenant router to send it
/// through when the origin is a connected third-party channel.
struct PlannedDelivery {
    delivery: FeedbackChannelDelivery,
    /// `Some` only for an available third-party channel: the one case where
    /// delivering is a side effect outside this database.
    router: Option<Arc<ChannelRouter>>,
}

async fn plan_delivery(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
    origin: &ChannelOrigin,
    needs: Vec<ChannelCapability>,
) -> PlannedDelivery {
    let feedback_id = record.id.0.to_string();
    let link = feedback_link(ctx, &record.task_id, &feedback_id);
    // Agent Harbor's own surfaces need no router: their delivery is this
    // record, read from the surface's feed.
    let router = if is_surface_channel(&origin.channel) {
        None
    } else {
        Some(tenant_router(ctx, tenant_ctx).await)
    };
    let capabilities = match &router {
        None => builtin_channel_capabilities(&origin.channel),
        Some(router) => channel_capabilities(router, &origin.channel),
    };
    let unmet = capabilities
        .as_ref()
        .map(|capabilities| capabilities.unmet(&needs))
        .unwrap_or_else(|| needs.clone());
    let mode = if unmet.is_empty() {
        FeedbackDeliveryMode::Request
    } else {
        FeedbackDeliveryMode::Announcement
    };
    let mut delivery = FeedbackChannelDelivery {
        channel: origin.channel.clone(),
        mode,
        needs,
        unmet,
        link,
        state: FeedbackDeliveryState::Delivered,
        platform_message_id: None,
        delivered_at: now_iso8601(),
        retracted_at: None,
        retraction: None,
        error: None,
    };
    if capabilities.is_none() {
        delivery.state = FeedbackDeliveryState::Failed;
        delivery.error = Some(format!(
            "channel '{}' is not available on this server; the request is reachable at its link",
            origin.channel
        ));
        return PlannedDelivery {
            delivery,
            router: None,
        };
    }
    PlannedDelivery { delivery, router }
}

/// Deliver a freshly created request on its origin channel and record the
/// delivery on the request. Returns the updated record.
///
/// Delivery failures do not fail request creation: the request is valid and
/// stays answerable through its link; the delivery is recorded as `failed`
/// with the reason, so nothing pretends the user was told.
///
/// Delivery is claimed before anything is sent (see
/// [`FeedbackDeliveryPrecondition`]), so it happens at most once however many
/// deliverers race for it -- the creating handler, a relay pass, a recovery
/// sweep. A caller that loses the race sends nothing and gets the request as
/// it stands, which may still show no delivery while the winner sends.
pub async fn deliver(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
    origin: &ChannelOrigin,
    needs: Vec<ChannelCapability>,
) -> ServerResult<FeedbackRequestRecord> {
    let planned = plan_delivery(ctx, tenant_ctx, record, origin, needs).await;
    deliver_planned(
        ctx,
        tenant_ctx,
        record,
        origin,
        planned,
        FeedbackDeliveryPrecondition::Unclaimed,
    )
    .await
}

/// Carry out a planned delivery whose current state is `from`.
async fn deliver_planned(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
    origin: &ChannelOrigin,
    planned: PlannedDelivery,
    from: FeedbackDeliveryPrecondition,
) -> ServerResult<FeedbackRequestRecord> {
    let store = ctx.feedback_store(tenant_ctx);
    let PlannedDelivery {
        mut delivery,
        router,
    } = planned;
    let Some(router) = router else {
        // A surface channel's delivery *is* this record (the surface reads it
        // from its feed), and an unavailable channel is not sent to: either
        // way recording it is the whole delivery, and the conditional write
        // makes it happen once.
        return record_outcome(&store, record, &from, &delivery).await;
    };

    // A third-party send is a side effect this database cannot undo or
    // repeat safely, so it is claimed first; a deliverer that does not get
    // the claim does not send.
    let Some(lease) = store
        .claim_channel_delivery(record.id, &from, FEEDBACK_DELIVERY_LEASE_SECS)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to claim delivery: {error}")))?
    else {
        return current_record(&store, record).await;
    };

    let feedback_id = record.id.0.to_string();
    let message = ChannelMessage {
        id: delivery_message_id(&feedback_id, &origin.channel),
        content: delivery_text(&record.question, &delivery, recorded_derived_mockup(record)),
        urgency: Urgency::High,
        title: Some("Agent Harbor needs your input".to_string()),
        category: Some(FEEDBACK_REQUEST_CATEGORY.to_string()),
        conversation: conversation_for(origin),
    };
    let channel = origin.channel.clone();
    match with_router(router, move |router| {
        router.deliver_to_channel(&channel, &message)
    })
    .await
    {
        Ok(receipt) => delivery.platform_message_id = receipt.platform_message_id,
        Err(error) => {
            tracing::warn!(feedback_id, channel = %origin.channel, %error, "feedback delivery failed");
            delivery.state = FeedbackDeliveryState::Failed;
            delivery.error = Some(error.to_string());
        }
    }
    record_outcome(
        &store,
        record,
        &FeedbackDeliveryPrecondition::Claimed(lease),
        &delivery,
    )
    .await
}

/// Record `delivery` if `from` still holds; otherwise another deliverer got
/// there first and its record stands.
async fn record_outcome(
    store: &FeedbackRequestStore<'_>,
    record: &FeedbackRequestRecord,
    from: &FeedbackDeliveryPrecondition,
    delivery: &FeedbackChannelDelivery,
) -> ServerResult<FeedbackRequestRecord> {
    match store
        .record_channel_delivery(record.id, from, &encode_delivery(delivery)?)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to record delivery: {error}")))?
    {
        Some(recorded) => Ok(recorded),
        None => current_record(store, record).await,
    }
}

async fn current_record(
    store: &FeedbackRequestStore<'_>,
    record: &FeedbackRequestRecord,
) -> ServerResult<FeedbackRequestRecord> {
    store
        .get(record.id)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("failed to read feedback request: {error}"))
        })?
        .ok_or_else(|| ServerError::Internal(format!("feedback request {} disappeared", record.id)))
}

/// The error recorded on a delivery whose send was interrupted with an
/// unknown outcome on a channel that cannot recognise a repeat.
fn interrupted_delivery_error(channel: &str) -> String {
    format!(
        "delivery to '{channel}' was interrupted and may or may not have reached it; it is not \
         sent again, because '{channel}' cannot recognise a repeated message and a duplicate \
         question is not something a channel can take back. The request is reachable at its link"
    )
}

/// What a recovery sweep does with a delivery that was claimed and never
/// recorded: whether its send reached the channel is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterruptedDelivery {
    /// Nothing was sent outside this database (an Agent Harbor surface, or a
    /// channel that is not available): record it as a first delivery would.
    Record,
    /// The channel recognises a repeat of the same message id: send again
    /// (at least once on the wire, once on the channel).
    Resend,
    /// The channel cannot recognise a repeat: record the delivery as failed
    /// with the reason and do not send again (at most once).
    RecordUncertain,
}

fn interrupted_delivery_action(third_party: bool, idempotent_sends: bool) -> InterruptedDelivery {
    match (third_party, idempotent_sends) {
        (false, _) => InterruptedDelivery::Record,
        (true, true) => InterruptedDelivery::Resend,
        (true, false) => InterruptedDelivery::RecordUncertain,
    }
}

/// The capabilities a stored request needs from a surface, recomputed from
/// the recorded row exactly as creation computed them from the request body.
fn recorded_needs(record: &FeedbackRequestRecord) -> Vec<ChannelCapability> {
    let attachments = record
        .attachments
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<FeedbackAttachment>>(value.clone()).ok());
    let options = record
        .options
        .as_ref()
        .and_then(|value| serde_json::from_value::<Vec<FeedbackOption>>(value.clone()).ok());
    ah_rest_api_contract::feedback_surface_needs(
        crate::handlers::feedback::db_to_contract_feedback_type(&record.feedback_type),
        attachments.as_deref(),
        options.as_deref(),
        record.content_dir.as_deref(),
    )
}

/// What one [`recover_undelivered`] pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeedbackDeliveryRecoveryReport {
    /// Never-attempted requests this pass delivered (or found delivered by a
    /// concurrent deliverer).
    pub delivered: usize,
    /// Interrupted deliveries this pass settled.
    pub interrupted: usize,
    /// Requests this pass could not settle, with the reason; the next pass
    /// tries them again.
    pub failures: Vec<String>,
}

/// Finish the deliveries a stopped server left behind.
///
/// A request row is committed before it is delivered on its origin channel,
/// so a server that stops in between leaves a pending request nobody was
/// told about. This pass, run at startup and periodically
/// ([`spawn_delivery_recovery`]), finds those requests across every tenant on
/// `backlog_pool` (the background-worker pool) and finishes them:
///
/// - a request never attempted, older than `unclaimed_grace_secs`, is
///   delivered exactly as its creator would have delivered it;
/// - a claimed delivery whose lease expired is an interrupted send with an
///   unknown outcome: on an Agent Harbor surface or an unavailable channel it
///   is recorded (nothing left this database), on a channel whose sends are
///   idempotent it is sent again under the same idempotency key, and on any
///   other channel it is recorded as failed with the reason, never sent twice.
///
/// Every step is a conditional write on the delivery state, so concurrent
/// passes (and the request's own creator) cannot deliver anything twice.
pub async fn recover_undelivered(
    ctx: &FeedbackDeliveryContext,
    backlog_pool: &sqlx::AnyPool,
    unclaimed_grace_secs: i64,
) -> anyhow::Result<FeedbackDeliveryRecoveryReport> {
    let system = ah_local_db::SystemContext::new(ah_local_db::SystemPrivilege);
    let backlog = FeedbackRequestStore::list_delivery_backlog(
        backlog_pool,
        &system,
        unclaimed_grace_secs,
        FEEDBACK_DELIVERY_RECOVERY_BATCH,
    )
    .await?;
    let mut report = FeedbackDeliveryRecoveryReport::default();
    for item in backlog {
        match recover_one(ctx, &item).await {
            Ok(()) if item.interrupted => report.interrupted += 1,
            Ok(()) => report.delivered += 1,
            Err(error) => report.failures.push(format!(
                "feedback request {} (org {}): {error}",
                item.id, item.org_id
            )),
        }
    }
    Ok(report)
}

async fn recover_one(
    ctx: &FeedbackDeliveryContext,
    item: &ah_local_db::FeedbackDeliveryBacklogItem,
) -> anyhow::Result<()> {
    let tenant = TenantContext::new(ah_local_db::TenantId::new(item.org_id.clone())?);
    let store = ctx.feedback_store(&tenant);
    let Some(record) = store.get(item.id).await? else {
        return Ok(());
    };
    let origin = recorded_origin(&record)
        .ok_or_else(|| anyhow::anyhow!("the request's recorded origin is unreadable"))?;
    let planned = plan_delivery(ctx, &tenant, &record, &origin, recorded_needs(&record)).await;
    if !item.interrupted {
        deliver_planned(
            ctx,
            &tenant,
            &record,
            &origin,
            planned,
            FeedbackDeliveryPrecondition::Unclaimed,
        )
        .await?;
        return Ok(());
    }
    let idempotent = planned
        .router
        .as_ref()
        .is_some_and(|router| router.sends_idempotently(&origin.channel));
    // Whether anything may have left this database depends on the channel,
    // not on whether it is connected right now: a Telegram send interrupted
    // before the bot was disconnected may still have reached the chat.
    let third_party = !is_surface_channel(&origin.channel);
    match interrupted_delivery_action(third_party, idempotent) {
        // `idempotent` implies a connected router, so the re-send has one.
        InterruptedDelivery::Resend => {
            deliver_planned(
                ctx,
                &tenant,
                &record,
                &origin,
                planned,
                FeedbackDeliveryPrecondition::ClaimExpired,
            )
            .await?;
        }
        InterruptedDelivery::Record => {
            record_outcome(
                &store,
                &record,
                &FeedbackDeliveryPrecondition::ClaimExpired,
                &planned.delivery,
            )
            .await?;
        }
        InterruptedDelivery::RecordUncertain => {
            let mut delivery = planned.delivery;
            delivery.state = FeedbackDeliveryState::Failed;
            delivery.error = Some(interrupted_delivery_error(&origin.channel));
            tracing::warn!(feedback_id = %record.id, channel = %origin.channel, "feedback delivery was interrupted with an unknown outcome; recorded as failed, not re-sent");
            record_outcome(
                &store,
                &record,
                &FeedbackDeliveryPrecondition::ClaimExpired,
                &delivery,
            )
            .await?;
        }
    }
    Ok(())
}

/// Run [`recover_undelivered`] now and then every
/// [`FEEDBACK_DELIVERY_RECOVERY_INTERVAL`] for the life of the server.
pub fn spawn_delivery_recovery(
    ctx: FeedbackDeliveryContext,
    backlog_pool: sqlx::AnyPool,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match recover_undelivered(&ctx, &backlog_pool, FEEDBACK_DELIVERY_RECOVERY_GRACE_SECS)
                .await
            {
                Ok(report) => {
                    if report.delivered + report.interrupted > 0 {
                        tracing::info!(
                            delivered = report.delivered,
                            interrupted = report.interrupted,
                            "recovered undelivered feedback requests"
                        );
                    }
                    for failure in report.failures {
                        tracing::warn!(%failure, "feedback delivery recovery failed");
                    }
                }
                Err(error) => tracing::warn!(%error, "feedback delivery recovery sweep failed"),
            }
            tokio::time::sleep(FEEDBACK_DELIVERY_RECOVERY_INTERVAL).await;
        }
    })
}

/// Withdraw a pending request, taking its delivery off the channel that
/// carried it, and record both in one write. Returns the withdrawn record.
///
/// The retraction happens *before* the request is marked withdrawn, and the
/// withdrawal and the retraction's outcome are written together
/// ([`FeedbackRequestStore::withdraw_with_channel_delivery`]). Marking the
/// request withdrawn first and recording the retraction afterwards -- the
/// channel call takes a network round trip in between -- would let any
/// reader (a surface's feed, the relay's poll, a client reading the request)
/// observe a withdrawn request whose delivery still claims to be live, and an
/// interruption in that window would leave it so for good, the message still
/// on the channel: a withdrawn request is never revisited. In this order an
/// interruption leaves the request pending, so the next withdrawal attempt
/// (a retried `DELETE`, the relay's next pass) retracts it again.
///
/// When the request can no longer be withdrawn (it was answered, withdrawn by
/// a concurrent caller, or reserved for answer delivery in the meantime) the
/// store's refusal is returned. If this call had already taken the delivery
/// off the channel and nobody else withdrew the request, that retraction is
/// still recorded, so the record does not claim a message that is gone.
pub async fn withdraw(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: FeedbackRequestRecord,
) -> ServerResult<FeedbackRequestRecord> {
    let store = ctx.feedback_store(tenant_ctx);
    let retracted = retracted_delivery(ctx, tenant_ctx, &record).await;
    let encoded = retracted.as_ref().map(encode_delivery).transpose()?;
    match store.withdraw_with_channel_delivery(record.id, encoded.as_ref()).await {
        Ok(withdrawn) => Ok(withdrawn),
        Err(refusal) => {
            let took_it_off_the_channel = retracted
                .as_ref()
                .is_some_and(|delivery| delivery.state == FeedbackDeliveryState::Retracted);
            if let (true, Some(delivery)) = (took_it_off_the_channel, encoded.as_ref()) {
                // A concurrent withdrawal records its own retraction; any
                // other end state (an answer) does not, so record ours.
                let current = store.get(record.id).await.map_err(|error| {
                    ServerError::Internal(format!("failed to read feedback request: {error}"))
                })?;
                if current.is_some_and(|current| {
                    !matches!(current.status, ah_local_db::FeedbackStatus::Withdrawn)
                }) {
                    store.set_channel_delivery(record.id, delivery).await.map_err(|error| {
                        ServerError::Internal(format!("failed to record retraction: {error}"))
                    })?;
                }
            }
            Err(refusal.into())
        }
    }
}

/// Take a request's delivery off the channel that carried it, and return the
/// delivery as it now stands: retracted, or still delivered with the reason
/// the retraction failed. `None` when there is nothing on a channel to
/// retract (no delivery recorded, or one that never reached the channel).
async fn retracted_delivery(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
) -> Option<FeedbackChannelDelivery> {
    let mut delivery = recorded_delivery(record)?;
    if delivery.state != FeedbackDeliveryState::Delivered {
        return None;
    }
    let origin = recorded_origin(record);

    let retraction = if is_surface_channel(&delivery.channel) {
        Ok(FeedbackRetraction::Feed)
    } else {
        let router = tenant_router(ctx, tenant_ctx).await;
        let receipt = ChannelReceipt {
            message_id: MessageId::new(),
            platform_message_id: delivery.platform_message_id.clone(),
            conversation: origin.as_ref().and_then(conversation_for),
        };
        let channel = delivery.channel.clone();
        let deleted = if receipt.platform_message_id.is_some() {
            let receipt = receipt.clone();
            with_router(router.clone(), move |router| {
                router.retract_on_channel(&channel, &receipt)
            })
            .await
        } else {
            Err(ChannelError::Unsupported(format!(
                "channel '{}' reported no message id to delete",
                delivery.channel
            )))
        };
        match deleted {
            Ok(()) => Ok(FeedbackRetraction::Deleted),
            // The platform cannot delete (an incoming webhook): tell the user
            // in the same conversation that the request no longer exists.
            Err(ChannelError::Unsupported(_)) => {
                let notice = ChannelMessage {
                    id: MessageId::new(),
                    content: format!(
                        "Withdrawn: \"{}\" no longer needs an answer. Ignore the earlier request.",
                        record.question
                    ),
                    urgency: Urgency::Normal,
                    title: Some("Agent Harbor request withdrawn".to_string()),
                    category: Some(FEEDBACK_WITHDRAWN_CATEGORY.to_string()),
                    conversation: receipt.conversation.clone(),
                };
                let channel = delivery.channel.clone();
                with_router(router, move |router| {
                    router.deliver_to_channel(&channel, &notice)
                })
                .await
                .map(|_| FeedbackRetraction::Notice)
            }
            Err(error) => Err(error),
        }
    };

    match retraction {
        Ok(retraction) => {
            delivery.state = FeedbackDeliveryState::Retracted;
            delivery.retracted_at = Some(now_iso8601());
            delivery.retraction = Some(retraction);
            delivery.error = None;
        }
        Err(error) => {
            // The announcement may still be on the channel; say so instead of
            // claiming a retraction that did not happen.
            tracing::warn!(feedback_id = %record.id, channel = %delivery.channel, %error, "feedback retraction failed");
            delivery.error = Some(format!("retraction failed: {error}"));
        }
    }
    Some(delivery)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delivery(
        mode: FeedbackDeliveryMode,
        unmet: Vec<ChannelCapability>,
    ) -> FeedbackChannelDelivery {
        FeedbackChannelDelivery {
            channel: "telegram".to_string(),
            mode,
            needs: vec![
                ChannelCapability::Annotation,
                ChannelCapability::InlineReply,
            ],
            unmet,
            link: "https://ah.example/tasks/t?feedback=1".to_string(),
            state: FeedbackDeliveryState::Delivered,
            platform_message_id: None,
            delivered_at: "2026-10-09T00:00:00.000Z".to_string(),
            retracted_at: None,
            retraction: None,
            error: None,
        }
    }

    #[test]
    fn announcement_text_names_what_is_missing_and_links_to_the_full_surface() {
        let text = delivery_text(
            "Which checkout?",
            &delivery(
                FeedbackDeliveryMode::Announcement,
                vec![
                    ChannelCapability::Annotation,
                    ChannelCapability::InlineReply,
                ],
            ),
            None,
        );
        assert!(text.starts_with("Which checkout?"));
        assert!(text.contains("drawing on the design"));
        assert!(text.contains("answering in place"));
        assert!(text.ends_with("https://ah.example/tasks/t?feedback=1"));
        assert!(!text.contains(ah_rest_api_contract::DERIVED_MOCKUP_DISCLAIMER));
    }

    /// A request about a derived mockup carries the disclaimer under the
    /// question in both delivery modes, so a chat user meets it before the
    /// link to the mockup.
    #[test]
    fn a_derived_mockup_delivery_carries_the_disclaimer_under_the_question() {
        for mode in [
            FeedbackDeliveryMode::Request,
            FeedbackDeliveryMode::Announcement,
        ] {
            let unmet = match mode {
                FeedbackDeliveryMode::Request => vec![],
                FeedbackDeliveryMode::Announcement => vec![ChannelCapability::Annotation],
            };
            let text = delivery_text(
                "Which checkout?",
                &delivery(mode, unmet),
                Some(DerivedMockup::new()),
            );
            assert!(
                text.starts_with(&format!(
                    "Which checkout?\n\n{}\n\n",
                    ah_rest_api_contract::DERIVED_MOCKUP_DISCLAIMER
                )),
                "{mode:?}: {text}"
            );
            assert!(text.ends_with("https://ah.example/tasks/t?feedback=1"));
        }
    }

    /// An interrupted delivery is re-sent only where the channel recognises
    /// the repeat; elsewhere it is recorded, never sent twice.
    #[test]
    fn an_interrupted_delivery_is_resent_only_on_an_idempotent_channel() {
        assert_eq!(
            interrupted_delivery_action(false, false),
            InterruptedDelivery::Record
        );
        assert_eq!(
            interrupted_delivery_action(true, true),
            InterruptedDelivery::Resend
        );
        assert_eq!(
            interrupted_delivery_action(true, false),
            InterruptedDelivery::RecordUncertain
        );
        // The idempotency key is the same on every attempt.
        assert_eq!(
            delivery_message_id("42", "telegram"),
            delivery_message_id("42", "telegram")
        );
        assert_ne!(
            delivery_message_id("42", "telegram"),
            delivery_message_id("43", "telegram")
        );
    }

    #[test]
    fn task_origin_defaults_to_the_rest_api_and_validates_declared_origins() {
        assert_eq!(
            task_origin_from_request(None).expect("default origin").channel,
            builtin_channel::REST_API
        );
        let launcher = ChannelOrigin::surface(builtin_channel::LAUNCHER);
        assert_eq!(
            task_origin_from_request(Some(&launcher)).expect("valid"),
            launcher
        );
        assert!(task_origin_from_request(Some(&ChannelOrigin::surface("Tray Menu"))).is_err());
    }
}
