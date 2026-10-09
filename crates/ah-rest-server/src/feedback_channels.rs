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
    Database, FeedbackRequestRecord, FeedbackRequestStore, TaskId, TaskStore, TenantContext,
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
    let tasks = TaskStore::for_database(ctx.db(), tenant_ctx);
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

/// Deliver a freshly created request on its origin channel and record the
/// delivery on the request. Returns the updated record.
///
/// Delivery failures do not fail request creation: the request is valid and
/// stays answerable through its link; the delivery is recorded as `failed`
/// with the reason, so nothing pretends the user was told.
pub async fn deliver(
    ctx: &FeedbackDeliveryContext,
    tenant_ctx: &TenantContext,
    record: &FeedbackRequestRecord,
    origin: &ChannelOrigin,
    needs: Vec<ChannelCapability>,
) -> ServerResult<FeedbackRequestRecord> {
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
    } else if let Some(router) = router {
        let message = ChannelMessage {
            id: MessageId::new(),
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
    }
    // A surface channel's delivery *is* this record: the surface reads it
    // from its feed.

    FeedbackRequestStore::for_database(ctx.db(), tenant_ctx)
        .set_channel_delivery(record.id, &encode_delivery(&delivery)?)
        .await
        .map_err(|error| ServerError::Internal(format!("failed to record delivery: {error}")))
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
    let store = FeedbackRequestStore::for_database(ctx.db(), tenant_ctx);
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
