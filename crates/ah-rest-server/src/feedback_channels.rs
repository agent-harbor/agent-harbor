// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel symmetry for feedback requests.
//!
//! `specs/Communication-Channels.md` § "Channel Symmetry": a feedback request
//! goes back on the channel its task arrived on. This module owns the steps
//! of that rule on the server:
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
//!    The same state machine carries the retraction a withdrawal owes when
//!    the request was withdrawn while its send was in flight: whoever settles
//!    the claim -- the sender recording its outcome, or a sweep after the
//!    sender died -- retracts it ([`settle_owed_retraction`]). A retraction
//!    the channel could not take right now is retried with a growing delay
//!    ([`retraction_retry_delay_secs`]), and a delivery whose outcome is
//!    unknown (`outcome_unknown`) is retracted by a withdrawal notice.
//! 5. **Telling a blip from an absence.** A channel store that cannot be read
//!    right now ([`ChannelStoreUnavailable`]) is not a channel that is not
//!    connected: the delivery is left unrecorded and retried later
//!    ([`FEEDBACK_DELIVERY_RETRY_SECS`]), never recorded as `failed`.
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

/// Parse a feedback-request timestamp as the store returns it: RFC 3339 from
/// SQLite, PostgreSQL's `timestamptz` text (`2026-10-11 10:00:00.123+00`)
/// from PostgreSQL.
pub(crate) fn parse_feedback_timestamp(
    text: &str,
) -> Result<chrono::DateTime<chrono::Utc>, String> {
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(text) {
        return Ok(at.with_timezone(&chrono::Utc));
    }
    chrono::DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f%#z")
        .map(|at| at.with_timezone(&chrono::Utc))
        .map_err(|err| format!("'{text}' is not a timestamp: {err}"))
}

/// Whether `record` has an `expires_at` that has passed. An unparsable expiry
/// is not treated as passed: the request keeps the answerability it had
/// before deadlines were enforced here, and the store compares the stored
/// text itself.
pub(crate) fn is_past_expiry(record: &FeedbackRequestRecord) -> bool {
    record.expires_at.as_deref().is_some_and(|expires_at| {
        parse_feedback_timestamp(expires_at).is_ok_and(|at| at <= chrono::Utc::now())
    })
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
///
/// Fails with [`ChannelStoreUnavailable`] when the store could not be read in
/// a way a later attempt may not repeat (the database was unreachable), for
/// the tenant's channel list or for `channel`'s own row. Every other channel
/// store problem yields a router without the channel, which callers report as
/// the channel not being available -- the case that is final.
async fn tenant_router(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    channel: &str,
) -> Result<Arc<ChannelRouter>, ChannelStoreUnavailable> {
    match crate::dependencies::load_tenant_channel_router(ctx.channel_store.as_ref(), tenant_ctx)
        .await
    {
        Ok(loaded) => match loaded.unreadable.get(channel) {
            Some(error) => Err(ChannelStoreUnavailable(format!(
                "channel '{channel}' could not be read from the channel store: {error}"
            ))),
            None => Ok(loaded.router),
        },
        Err(error) if error.is_transient() => Err(ChannelStoreUnavailable(format!(
            "the tenant's channels could not be read from the channel store: {error}"
        ))),
        Err(error) => {
            tracing::warn!(%error, "the tenant's channel store is unreadable; no third-party channel is available");
            Ok(Arc::new(ChannelRouter::cli_only()))
        }
    }
}

/// Reading the tenant's channels from the channel store failed in a way a
/// later attempt may not repeat (see [`ah_bot_manager::ChannelStoreError::is_transient`]).
///
/// Whether the channel is connected is then unknown, so nothing is decided
/// from it: a delivery is left unrecorded and deferred, never recorded as
/// `failed` -- a database blip must not turn into a permanent "channel not
/// available" on a request whose channel is connected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelStoreUnavailable(String);

impl std::fmt::Display for ChannelStoreUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ChannelStoreUnavailable {}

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

/// How long a delivery (or an owed retraction) waits before the next attempt
/// when it could not be planned because the channel store was unreachable
/// ([`ChannelStoreUnavailable`]). Longer than the sweep interval, so an outage
/// costs each affected request one attempt per minute rather than one per
/// pass, and the rows it defers drop out of the backlog meanwhile instead of
/// filling every pass's batch.
pub const FEEDBACK_DELIVERY_RETRY_SECS: i64 = 60;

/// The delay before the first retry of a retraction that failed because the
/// channel was unreachable ([`ChannelError::is_transient`]); each further
/// failure doubles it, up to [`FEEDBACK_RETRACTION_RETRY_MAX_SECS`].
pub const FEEDBACK_RETRACTION_RETRY_BASE_SECS: i64 = 60;

/// The longest delay between two attempts at a retraction.
pub const FEEDBACK_RETRACTION_RETRY_MAX_SECS: i64 = 3_600;

/// How many transiently failed attempts a retraction gets before the failure
/// is recorded as final. With the delays above the last attempt comes about
/// six hours after the first -- long enough to ride out a platform outage,
/// short enough that Telegram still lets a bot delete its message (48 hours).
pub const FEEDBACK_RETRACTION_MAX_ATTEMPTS: u32 = 12;

/// The delay before the next attempt at a retraction that has failed
/// transiently `failed_attempts` times (at least once): the base delay,
/// doubled per further failure, capped.
pub fn retraction_retry_delay_secs(failed_attempts: u32) -> i64 {
    let doublings = failed_attempts.saturating_sub(1).min(20);
    FEEDBACK_RETRACTION_RETRY_BASE_SECS
        .saturating_mul(1_i64 << doublings)
        .min(FEEDBACK_RETRACTION_RETRY_MAX_SECS)
}

/// Whether `delivery` may be on its channel right now, so that withdrawing
/// its request owes a retraction: it was delivered, or its send failed in a
/// way that does not say whether the message arrived (`outcome_unknown`),
/// which a withdrawal notice retracts. The store reads the same predicate
/// from the recorded JSON.
fn delivery_owes_retraction(delivery: &FeedbackChannelDelivery) -> bool {
    match delivery.state {
        FeedbackDeliveryState::Delivered => true,
        FeedbackDeliveryState::Failed => delivery.outcome_unknown,
        FeedbackDeliveryState::Retracted => false,
    }
}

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
) -> Result<PlannedDelivery, ChannelStoreUnavailable> {
    let feedback_id = record.id.0.to_string();
    let link = feedback_link(ctx, &record.task_id, &feedback_id);
    // Agent Harbor's own surfaces need no router: their delivery is this
    // record, read from the surface's feed.
    let router = if is_surface_channel(&origin.channel) {
        None
    } else {
        Some(tenant_router(ctx, tenant_ctx, &origin.channel).await?)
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
        outcome_unknown: false,
        retraction_attempts: 0,
    };
    if capabilities.is_none() {
        delivery.state = FeedbackDeliveryState::Failed;
        delivery.error = Some(format!(
            "channel '{}' is not available on this server; the request is reachable at its link",
            origin.channel
        ));
        return Ok(PlannedDelivery {
            delivery,
            router: None,
        });
    }
    Ok(PlannedDelivery { delivery, router })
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
///
/// When the tenant's channels cannot be read right now
/// ([`ChannelStoreUnavailable`]) nothing is recorded: the request stays
/// `pending` and the recovery sweep delivers it once its grace period has
/// passed, instead of a database blip being recorded as a final failure.
pub async fn deliver(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
    origin: &ChannelOrigin,
    needs: Vec<ChannelCapability>,
) -> ServerResult<FeedbackRequestRecord> {
    let planned = match plan_delivery(ctx, tenant_ctx, record, origin, needs).await {
        Ok(planned) => planned,
        Err(unavailable) => {
            tracing::warn!(feedback_id = %record.id, channel = %origin.channel, %unavailable, "feedback delivery left to the recovery sweep: the channel store could not be read");
            return Ok(record.clone());
        }
    };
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
            // A channel that was unreachable or answered with a temporary
            // failure (a timeout, a 5xx) does not say whether it posted the
            // message first, so a later withdrawal still owes it a notice.
            delivery.outcome_unknown = error.is_transient();
            delivery.error = Some(error.to_string());
        }
    }
    // The request may have been withdrawn while the send was in flight. The
    // withdrawal could not retract a message that did not exist yet, so the
    // store keeps the claim (`in_flight`, same lease) when it records a live
    // delivery on a withdrawn request, and this holder retracts it now. If
    // this process dies before that, the lease expires and the sweep does.
    let claimed = FeedbackDeliveryPrecondition::Claimed(lease.clone());
    match store
        .record_channel_delivery(record.id, &claimed, &encode_delivery(&delivery)?)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to record delivery: {error}")))?
    {
        Some(recorded)
            if matches!(recorded.status, ah_local_db::FeedbackStatus::Withdrawn)
                && delivery_owes_retraction(&delivery) =>
        {
            tracing::info!(feedback_id, channel = %origin.channel, "feedback request was withdrawn while its delivery was in flight; retracting it");
            match settle_owed_retraction(ctx, tenant_ctx, recorded, &lease).await {
                Ok(RetractionOutcome::Recorded(record) | RetractionOutcome::Retrying(record)) => {
                    Ok(record)
                }
                Ok(RetractionOutcome::Deferred) => current_record(&store, record).await,
                Err(error) => {
                    // The withdrawal and the delivery are both recorded and
                    // the retraction stays owed under this claim; the sweep
                    // finishes it once the lease expires.
                    tracing::warn!(feedback_id, %error, "retracting a delivery withdrawn in flight failed; the recovery sweep retries it");
                    current_record(&store, record).await
                }
            }
        }
        Some(recorded) => Ok(recorded),
        None => current_record(&store, record).await,
    }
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
    /// Interrupted deliveries this pass settled, including retractions a
    /// withdrawal left owed.
    pub interrupted: usize,
    /// Requests this pass could not plan because the channel store could not
    /// be read; each was deferred by [`FEEDBACK_DELIVERY_RETRY_SECS`] and is
    /// retried by a later pass. Nothing was recorded on them.
    pub deferred: usize,
    /// Owed retractions this pass attempted that failed because the channel
    /// was unreachable; each is retried after a growing delay
    /// ([`retraction_retry_delay_secs`]).
    pub retrying: usize,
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
///   other channel it is recorded as failed with the reason, never sent twice;
/// - a claim whose lease expired on a *withdrawn* request is a retraction
///   still owed (the request was withdrawn while its send was in flight, and
///   whoever held the send died before retracting): it is retracted, never
///   re-sent ([`settle_owed_retraction`]).
///
/// A request that cannot be planned because the channel store is unreachable
/// is deferred ([`FEEDBACK_DELIVERY_RETRY_SECS`]) rather than recorded.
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
            Ok(Recovered::Deferred) => report.deferred += 1,
            Ok(Recovered::Retrying) => report.retrying += 1,
            Ok(Recovered::Settled) if item.interrupted => report.interrupted += 1,
            Ok(Recovered::Settled) => report.delivered += 1,
            Err(error) => report.failures.push(format!(
                "feedback request {} (org {}): {error}",
                item.id, item.org_id
            )),
        }
    }
    Ok(report)
}

/// What [`recover_one`] did with a backlog item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recovered {
    /// Delivered, recorded, retracted -- or found settled by someone else.
    Settled,
    /// Deferred: the channel store could not be read.
    Deferred,
    /// An owed retraction failed transiently and is scheduled again.
    Retrying,
}

async fn recover_one(
    ctx: &FeedbackDeliveryContext,
    item: &ah_local_db::FeedbackDeliveryBacklogItem,
) -> anyhow::Result<Recovered> {
    let tenant = TenantContext::new(ah_local_db::TenantId::new(item.org_id.clone())?);
    let store = ctx.feedback_store(&tenant);
    let Some(record) = store.get(item.id).await? else {
        return Ok(Recovered::Settled);
    };
    if item.interrupted && matches!(record.status, ah_local_db::FeedbackStatus::Withdrawn) {
        // A withdrawn request is never delivered again; what its expired
        // claim stands for is a retraction nobody finished.
        return take_over_owed_retraction(ctx, &tenant, &record).await;
    }
    let origin = recorded_origin(&record)
        .ok_or_else(|| anyhow::anyhow!("the request's recorded origin is unreadable"))?;
    let from = if item.interrupted {
        FeedbackDeliveryPrecondition::ClaimExpired
    } else {
        FeedbackDeliveryPrecondition::Unclaimed
    };
    let planned = match plan_delivery(ctx, &tenant, &record, &origin, recorded_needs(&record)).await
    {
        Ok(planned) => planned,
        Err(unavailable) => {
            tracing::warn!(feedback_id = %record.id, channel = %origin.channel, %unavailable, "feedback delivery deferred: the channel store could not be read");
            store
                .defer_channel_delivery(record.id, &from, FEEDBACK_DELIVERY_RETRY_SECS)
                .await?;
            return Ok(Recovered::Deferred);
        }
    };
    if !item.interrupted {
        deliver_planned(ctx, &tenant, &record, &origin, planned, from).await?;
        return Ok(Recovered::Settled);
    }
    let idempotent = planned
        .router
        .as_ref()
        .is_some_and(|router| router.sends_idempotently(&origin.channel));
    // Whether anything may have left this database depends on the channel,
    // not on whether it is connected right now: a Telegram send interrupted
    // before the bot was disconnected may still have reached the chat.
    let third_party = !is_surface_channel(&origin.channel);
    let delivery = match interrupted_delivery_action(third_party, idempotent) {
        // `idempotent` implies a connected router, so the re-send has one.
        InterruptedDelivery::Resend => {
            deliver_planned(ctx, &tenant, &record, &origin, planned, from).await?;
            return Ok(Recovered::Settled);
        }
        InterruptedDelivery::Record => planned.delivery,
        InterruptedDelivery::RecordUncertain => {
            let mut delivery = planned.delivery;
            delivery.state = FeedbackDeliveryState::Failed;
            delivery.outcome_unknown = true;
            delivery.error = Some(interrupted_delivery_error(&origin.channel));
            tracing::warn!(feedback_id = %record.id, channel = %origin.channel, "feedback delivery was interrupted with an unknown outcome; recorded as failed, not re-sent");
            delivery
        }
    };
    // Recorded only while the request is not withdrawn: a withdrawal that
    // lands after this pass read the request turns the interrupted send into
    // an owed retraction, which must not be closed as a plain failure.
    if store
        .record_channel_delivery_unless_withdrawn(record.id, &from, &encode_delivery(&delivery)?)
        .await?
        .is_none()
    {
        let current = current_record(&store, &record).await?;
        if matches!(current.status, ah_local_db::FeedbackStatus::Withdrawn) {
            return take_over_owed_retraction(ctx, &tenant, &current).await;
        }
    }
    Ok(Recovered::Settled)
}

/// Claim the expired claim of a withdrawn request and finish the retraction
/// it owes. Losing the claim means another sweep (or the withdrawing caller)
/// is finishing it.
async fn take_over_owed_retraction(
    ctx: &FeedbackDeliveryContext,
    tenant: &TenantContext,
    record: &FeedbackRequestRecord,
) -> anyhow::Result<Recovered> {
    let store = ctx.feedback_store(tenant);
    let Some(lease) = store
        .claim_channel_delivery(
            record.id,
            &FeedbackDeliveryPrecondition::ClaimExpired,
            FEEDBACK_DELIVERY_LEASE_SECS,
        )
        .await?
    else {
        return Ok(Recovered::Settled);
    };
    // Re-read under the claim: the delivery recorded now is the one to take
    // back.
    let record = current_record(&store, record).await?;
    Ok(
        match settle_owed_retraction(ctx, tenant, record, &lease).await? {
            RetractionOutcome::Recorded(_) => Recovered::Settled,
            RetractionOutcome::Retrying(_) => Recovered::Retrying,
            RetractionOutcome::Deferred => Recovered::Deferred,
        },
    )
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
/// interruption in that window would leave it so. In this order an
/// interruption leaves the request pending, so the next withdrawal attempt
/// (a retried `DELETE`, the relay's next pass) retracts it again.
///
/// When this call retracts nothing -- the delivery had not been recorded yet
/// (its send is in flight), the record it read was already stale, or the
/// channel store could not be read -- the withdrawal write keeps the
/// retraction owed on the delivery state machine instead of dropping it, and
/// this call then tries to finish it itself ([`complete_owed_retraction`]).
/// A send still in flight is retracted by its holder when it records the
/// outcome; anything left over is finished by the recovery sweep.
///
/// When the retraction fails because the channel was unreachable, the
/// withdrawal records the failed attempt and leaves the retraction owed with
/// a retry time ([`retraction_retry_delay_secs`]); the recovery sweep tries
/// again then. A failure that will repeat is recorded as final.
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
    let attempt = match retracted_delivery(ctx, tenant_ctx, &record).await {
        Ok(attempt) => attempt,
        Err(unavailable) => {
            // Nothing was taken off the channel; withdrawing without a
            // delivery leaves the retraction owed (see above).
            tracing::warn!(feedback_id = %record.id, %unavailable, "retraction on withdrawal deferred: the channel store could not be read");
            None
        }
    };
    let encoded = attempt.as_ref().map(|attempt| encode_delivery(&attempt.delivery)).transpose()?;
    let written = match (&attempt, &encoded) {
        // The channel was unreachable: the withdrawal records the failed
        // attempt and leaves the retraction owed, retried by the sweep once
        // the delay has passed.
        (Some(attempt), Some(delivery)) if attempt.retry => {
            store
                .withdraw_with_retraction_retry(
                    record.id,
                    delivery,
                    retraction_retry_delay_secs(attempt.delivery.retraction_attempts),
                )
                .await
        }
        _ => store.withdraw_with_channel_delivery(record.id, encoded.as_ref()).await,
    };
    match written {
        Ok(withdrawn) if encoded.is_none() => {
            Ok(complete_owed_retraction(ctx, tenant_ctx, withdrawn).await)
        }
        Ok(withdrawn) => Ok(withdrawn),
        Err(refusal) => {
            let took_it_off_the_channel = attempt
                .as_ref()
                .is_some_and(|attempt| attempt.delivery.state == FeedbackDeliveryState::Retracted);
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

/// Finish, right away, a retraction the withdrawal of `withdrawn` left owed,
/// when nobody else holds it: claim it (an owed retraction is armed with an
/// already-expired lease) and settle it. A claim held by a send still in
/// flight is not taken -- that sender retracts when it records its outcome.
///
/// The withdrawal is already committed, so a failure here is not the
/// caller's error: it is logged, the obligation stays on the row, and the
/// recovery sweep finishes it. Returns the request as it now stands.
async fn complete_owed_retraction(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    withdrawn: FeedbackRequestRecord,
) -> FeedbackRequestRecord {
    let store = ctx.feedback_store(tenant_ctx);
    let attempt = async {
        let Some(lease) = store
            .claim_channel_delivery(
                withdrawn.id,
                &FeedbackDeliveryPrecondition::ClaimExpired,
                FEEDBACK_DELIVERY_LEASE_SECS,
            )
            .await
            .map_err(|error| {
                ServerError::Internal(format!("failed to claim retraction: {error}"))
            })?
        else {
            return ServerResult::Ok(None);
        };
        let record = current_record(&store, &withdrawn).await?;
        match settle_owed_retraction(ctx, tenant_ctx, record, &lease).await? {
            RetractionOutcome::Recorded(record) | RetractionOutcome::Retrying(record) => {
                Ok(Some(record))
            }
            RetractionOutcome::Deferred => Ok(None),
        }
    };
    match attempt.await {
        Ok(Some(record)) => record,
        Ok(None) => current_record(&store, &withdrawn).await.unwrap_or(withdrawn),
        Err(error) => {
            tracing::warn!(feedback_id = %withdrawn.id, %error, "finishing the retraction owed by a withdrawal failed; the recovery sweep retries it");
            withdrawn
        }
    }
}

/// What [`settle_owed_retraction`] did.
#[derive(Debug)]
enum RetractionOutcome {
    /// The retraction (or the finding that there was nothing to retract) is
    /// recorded and the delivery is `done`; the request as it now stands. Also
    /// returned, with the current request, when the claim was lost meanwhile.
    Recorded(FeedbackRequestRecord),
    /// The channel was unreachable: the failed attempt is recorded and the
    /// claim released with a retry time that grows with each failure
    /// ([`retraction_retry_delay_secs`]); a later sweep tries again. The
    /// request as it now stands.
    Retrying(FeedbackRequestRecord),
    /// The channel store could not be read; the claim was released with a
    /// retry time and a later sweep finishes it.
    Deferred,
}

/// Retract the delivery of the withdrawn `record` while holding its claim
/// `lease`, and record the outcome.
///
/// What is retracted depends on what is known about the delivery:
///
/// - **recorded live** (`delivered`, with the platform message id when the
///   channel gave one): taken off the channel exactly as a withdrawal does --
///   deleted where the platform can delete, a withdrawal notice where it
///   cannot, `retracted` on a surface feed;
/// - **recorded with an unknown outcome** (`failed` with `outcome_unknown`:
///   the send was interrupted, or failed in a way that does not say whether
///   it arrived) or **not recorded at all** (a third-party send interrupted
///   before its outcome was recorded, then withdrawn): there is no message id
///   to delete, so a withdrawal notice is posted in the conversation -- the
///   only retraction that is right whether or not the question arrived. The
///   request itself is never sent again;
/// - **recorded, definitely not on the channel** (`failed`, already
///   `retracted`): the delivery is closed as it stands.
///
/// A retraction that succeeds, or fails in a way that will repeat, is
/// recorded and the delivery is `done`. One that fails because the channel
/// was unreachable is recorded with its error and attempt count and stays
/// owed: the claim is released with a retry time that grows with every
/// failure ([`retraction_retry_delay_secs`]), until
/// [`FEEDBACK_RETRACTION_MAX_ATTEMPTS`] makes the failure final.
///
/// Retraction is at least once: a holder that dies after the platform call
/// and before recording it leaves the claim to expire, and the sweep retracts
/// again (a second `deleteMessage` of a deleted message fails harmlessly and
/// is recorded as such; a second notice is possible). The question it takes
/// back is still delivered at most once.
async fn settle_owed_retraction(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: FeedbackRequestRecord,
    lease: &str,
) -> ServerResult<RetractionOutcome> {
    let store = ctx.feedback_store(tenant_ctx);
    let attempt = match recorded_delivery(&record) {
        Some(delivery) if delivery.state == FeedbackDeliveryState::Delivered => {
            retract_delivery(ctx, tenant_ctx, &record, delivery).await.map(Some)
        }
        Some(delivery) if delivery_owes_retraction(&delivery) => {
            unknown_outcome_retraction(ctx, tenant_ctx, &record, Some(delivery)).await
        }
        Some(_) => Ok(None),
        None => unknown_outcome_retraction(ctx, tenant_ctx, &record, None).await,
    };
    let attempt = match attempt {
        Ok(attempt) => attempt,
        Err(unavailable) => {
            tracing::warn!(feedback_id = %record.id, %unavailable, "owed retraction deferred: the channel store could not be read");
            store
                .defer_channel_delivery(
                    record.id,
                    &FeedbackDeliveryPrecondition::Claimed(lease.to_string()),
                    FEEDBACK_DELIVERY_RETRY_SECS,
                )
                .await
                .map_err(|error| {
                    ServerError::Internal(format!("failed to defer retraction: {error}"))
                })?;
            return Ok(RetractionOutcome::Deferred);
        }
    };
    if let Some(attempt) = attempt.as_ref().filter(|attempt| attempt.retry) {
        let delay = retraction_retry_delay_secs(attempt.delivery.retraction_attempts);
        tracing::warn!(feedback_id = %record.id, attempts = attempt.delivery.retraction_attempts, delay_secs = delay, "owed retraction failed transiently; retrying later");
        let retrying = store
            .retry_channel_retraction(
                record.id,
                lease,
                &encode_delivery(&attempt.delivery)?,
                delay,
            )
            .await
            .map_err(|error| {
                ServerError::Internal(format!("failed to schedule the retraction again: {error}"))
            })?;
        return Ok(match retrying {
            Some(retrying) => RetractionOutcome::Retrying(retrying),
            None => RetractionOutcome::Recorded(current_record(&store, &record).await?),
        });
    }
    let encoded = attempt.as_ref().map(|attempt| encode_delivery(&attempt.delivery)).transpose()?;
    let recorded = store
        .record_channel_retraction(record.id, lease, encoded.as_ref())
        .await
        .map_err(|error| ServerError::Internal(format!("failed to record retraction: {error}")))?;
    Ok(RetractionOutcome::Recorded(match recorded {
        Some(recorded) => recorded,
        None => current_record(&store, &record).await?,
    }))
}

/// One attempt to retract a delivery: the delivery as it now stands, and
/// whether the attempt failed in a way a later attempt may not repeat and
/// should be made again ([`ChannelError::is_transient`], within
/// [`FEEDBACK_RETRACTION_MAX_ATTEMPTS`]).
#[derive(Debug)]
struct RetractionAttempt {
    delivery: FeedbackChannelDelivery,
    retry: bool,
}

/// The retraction of a withdrawn request's third-party delivery whose
/// outcome is unknown: `recorded` (a `failed` delivery with
/// `outcome_unknown`), or `None` for a send interrupted before its outcome
/// was recorded. Either way there is no message id to delete, so a withdrawal
/// notice is posted. `Ok(None)` when nothing can have left this database (an
/// Agent Harbor surface, or no readable origin).
async fn unknown_outcome_retraction(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
    recorded: Option<FeedbackChannelDelivery>,
) -> Result<Option<RetractionAttempt>, ChannelStoreUnavailable> {
    let Some(origin) = recorded_origin(record) else {
        return Ok(None);
    };
    if is_surface_channel(&origin.channel) {
        return Ok(None);
    }
    let unretracted = |reason: String| {
        format!(
            "{} It was withdrawn meanwhile, and {reason}",
            interrupted_delivery_error(&origin.channel)
        )
    };
    let delivery = match recorded {
        Some(recorded) => recorded,
        None => {
            let planned =
                plan_delivery(ctx, tenant_ctx, record, &origin, recorded_needs(record)).await?;
            if planned.router.is_none() {
                let mut delivery = planned.delivery;
                delivery.state = FeedbackDeliveryState::Failed;
                delivery.outcome_unknown = true;
                delivery.error = Some(unretracted(format!(
                    "no withdrawal notice could be posted because '{}' is not available on this \
                     server",
                    origin.channel
                )));
                return Ok(Some(RetractionAttempt {
                    delivery,
                    retry: false,
                }));
            }
            planned.delivery
        }
    };
    // Retract it as a delivery with no message id, which posts the notice.
    let mut notice = delivery;
    notice.state = FeedbackDeliveryState::Delivered;
    notice.platform_message_id = None;
    let mut attempt = retract_delivery(ctx, tenant_ctx, record, notice).await?;
    attempt.delivery.outcome_unknown = true;
    if attempt.delivery.state != FeedbackDeliveryState::Retracted {
        let reason = attempt.delivery.error.take().unwrap_or_default();
        attempt.delivery.state = FeedbackDeliveryState::Failed;
        attempt.delivery.error = Some(unretracted(format!(
            "the withdrawal notice was not posted ({reason})"
        )));
    }
    Ok(Some(attempt))
}

/// Take a request's recorded delivery off the channel that carried it, and
/// return the attempt (see [`RetractionAttempt`]). `Ok(None)` when nothing
/// can be on a channel (no delivery recorded, or one that definitely never
/// reached it). A delivery whose outcome is unknown is retracted by a
/// withdrawal notice ([`unknown_outcome_retraction`]).
async fn retracted_delivery(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
) -> Result<Option<RetractionAttempt>, ChannelStoreUnavailable> {
    let Some(delivery) = recorded_delivery(record) else {
        return Ok(None);
    };
    match delivery.state {
        FeedbackDeliveryState::Delivered => {
            retract_delivery(ctx, tenant_ctx, record, delivery).await.map(Some)
        }
        _ if delivery_owes_retraction(&delivery) => {
            unknown_outcome_retraction(ctx, tenant_ctx, record, Some(delivery)).await
        }
        _ => Ok(None),
    }
}

/// Take the live `delivery` of `record` off its channel: deleted where the
/// platform can delete the message (and reported its id), a withdrawal notice
/// in the same conversation where it cannot, `retracted` on a surface feed.
///
/// Returns the attempt: the delivery retracted, or still as it was with the
/// reason the retraction failed. A failure because the channel was
/// unreachable counts against [`FEEDBACK_RETRACTION_MAX_ATTEMPTS`] in
/// `retraction_attempts` and asks for a retry until the limit is reached;
/// any other failure is final. Fails only when the channel store could not
/// be read, in which case nothing was attempted.
async fn retract_delivery(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
    mut delivery: FeedbackChannelDelivery,
) -> Result<RetractionAttempt, ChannelStoreUnavailable> {
    let origin = recorded_origin(record);

    let retraction = if is_surface_channel(&delivery.channel) {
        Ok(FeedbackRetraction::Feed)
    } else {
        let router = tenant_router(ctx, tenant_ctx, &delivery.channel).await?;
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
            // The platform cannot delete (an incoming webhook), or there is
            // no message id to delete: tell the user in the same
            // conversation that the request no longer exists.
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

    let mut retry = false;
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
            if error.is_transient() {
                delivery.retraction_attempts = delivery.retraction_attempts.saturating_add(1);
                retry = delivery.retraction_attempts < FEEDBACK_RETRACTION_MAX_ATTEMPTS;
                delivery.error = Some(if retry {
                    format!(
                        "retraction failed (attempt {}; it is retried): {error}",
                        delivery.retraction_attempts
                    )
                } else {
                    format!(
                        "retraction failed {} times; giving up: {error}",
                        delivery.retraction_attempts
                    )
                });
            } else {
                delivery.error = Some(format!("retraction failed: {error}"));
            }
        }
    }
    Ok(RetractionAttempt { delivery, retry })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A retraction retried after transient failures waits a minute, then
    /// twice as long after each further failure, never more than an hour,
    /// and the limit is reached within Telegram's 48-hour deletion window.
    /// Fails if the delay does not grow (a long outage would be retried at
    /// the same pace for hours) or grows without bound.
    #[test]
    #[serial_test::parallel(env)]
    fn retraction_retries_back_off_up_to_an_hour() {
        let delays: Vec<i64> = (1..=FEEDBACK_RETRACTION_MAX_ATTEMPTS)
            .map(retraction_retry_delay_secs)
            .collect();
        assert_eq!(
            delays[..7],
            [
                60,
                120,
                240,
                480,
                960,
                1_920,
                FEEDBACK_RETRACTION_RETRY_MAX_SECS
            ]
        );
        assert!(delays.iter().all(|delay| *delay <= FEEDBACK_RETRACTION_RETRY_MAX_SECS));
        assert_eq!(
            retraction_retry_delay_secs(u32::MAX),
            FEEDBACK_RETRACTION_RETRY_MAX_SECS
        );
        let until_given_up: i64 = delays[..delays.len() - 1].iter().sum();
        assert!(until_given_up < 48 * 3_600, "{until_given_up}s");
    }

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
            outcome_unknown: false,
            retraction_attempts: 0,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
