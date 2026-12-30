// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Conversation dispatch onto task creation
//! (`specs/External-Conversation-Routing.md` § "Conversation dispatch";
//! `specs/Execution-Profiles.md` § "Caller adapters"; campaign milestone
//! WA5).
//!
//! An inbound chat message used to start an agent process directly
//! (`RealAgentHandler` shelled out to `claude --print` / `codex --prompt`
//! in the registration's workspace): no task, no contract, no admission, and
//! a reply only for as long as the process ran. [`ConversationTaskHandler`]
//! replaces it. Each inbound message becomes an ordinary task created through
//! the one admission path, and its reply is delivered later, in order, by the
//! conversation's [`ConversationDelivery`]:
//!
//! 1. **Record.** The message is recorded as a conversation dispatch
//!    (`conversation_dispatches`) at the next position of its conversation,
//!    keyed by its identity on the network, so a redelivered webhook or a
//!    re-polled update finds its dispatch instead of launching twice.
//! 2. **Admit.** The task is created through
//!    [`crate::handlers::tasks::create_task_from_body`], caller
//!    `conversation` (reference `<channel>/<conversation>/<message>`), the
//!    dispatch as its idempotency key, the channel as its binding (whose
//!    budget ledger must admit it, [`crate::binding_ledger`]). **The launch
//!    settings come only from the channel registration**, which is
//!    authenticated configuration: its `execution_profile` (and the legacy
//!    `agent`, `model` and `workspace`). The message text is the task's
//!    prompt and nothing else: a message naming a profile, tenant, credential
//!    or permission changes nothing in the contract, and the tenant is the
//!    one the dispatcher resolved from the sender's binding, never from text.
//!    A refusal becomes the reply.
//! 3. **Deliver in order.** When the task's sessions have all finished, its
//!    answer becomes the reply. A registration with `approval = "draft"`
//!    holds it as a draft until it is approved or rejected
//!    (`POST /api/v1/conversation-dispatches/{id}/{approve,reject}`). A reply
//!    is delivered only when every earlier dispatch of its conversation is
//!    settled, and its delivery is recorded once, with its receipt (the
//!    outbound `channel_messages` row). All of it is read back from the
//!    database on every pass, so ordering, pending drafts and receipts carry
//!    over a server restart unchanged.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::channel_registry::ChannelRegistration;
use ah_core::communication::InboundMessage;
use ah_local_db::{ConversationDispatches, NewDispatch, StoredDispatch, TeamContext};
use ah_local_db::{TenantContext, TenantId};
use ah_rest_api_contract::{
    ConversationDispatch, ConversationDispatchState, LaunchCaller, LaunchCallerKind, SessionEvent,
    SessionLogLevel,
};
use tracing::{debug, info, warn};

use crate::admission::TaskLaunchOrigin;
use crate::channel_inbound::{HandlerContext, HandlerReply, MessageHandler};
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The registration key naming the execution profile a channel's tasks
/// launch under.
pub const EXECUTION_PROFILE_KEY: &str = "execution_profile";
/// The registration key choosing the reply approval policy (`autonomous`,
/// the default, or `draft`).
pub const APPROVAL_KEY: &str = "approval";

/// The registration key carrying the `channels` row a per-bot worker serves:
/// conversation dispatch re-reads that row at every launch, so a change made
/// through the authenticated channel API applies to the next message even
/// while the worker keeps running.
pub const CHANNEL_ROW_KEY: &str = "channel_row_id";

/// How often a delivery pass runs.
const DELIVERY_INTERVAL: Duration = Duration::from_millis(500);
/// How long a dispatch may stay `launching` before a delivery pass treats it
/// as interrupted (a server that stopped between recording it and creating
/// its task) and launches it again under the same idempotency key.
const RELAUNCH_AFTER: Duration = Duration::from_secs(30);

/// The launch settings of a channel registration: authenticated
/// configuration, the only source of a conversation task's settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversationLaunch {
    /// The execution profile its tasks launch under.
    pub execution_profile: Option<String>,
    /// The legacy agent (`claude`, `codex`, an ACP agent name).
    pub agent: Option<String>,
    /// The legacy model.
    pub model: Option<String>,
    /// The legacy working directory, run in place.
    pub workspace: Option<String>,
    /// `autonomous` or `draft`.
    pub approval: String,
}

impl ConversationLaunch {
    /// The settings `registration` carries.
    pub fn from_registration(registration: &ChannelRegistration) -> Self {
        let get = |key: &str| {
            registration
                .config
                .get(key)
                .map(|value| value.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let approval = match get(APPROVAL_KEY).as_deref() {
            Some("draft") => "draft",
            _ => "autonomous",
        };
        Self {
            execution_profile: get(EXECUTION_PROFILE_KEY),
            agent: registration.agent().map(str::to_string),
            model: registration.model().map(str::to_string),
            workspace: registration.workspace().map(str::to_string),
            approval: approval.to_string(),
        }
    }

    /// The task request a message launches: `prompt` is the message text and
    /// is the only field the message supplies.
    pub fn request(&self, prompt: &str) -> serde_json::Value {
        let agents = match &self.agent {
            // A profile supplies its agents; inline agents would be an
            // ambiguous duplicate.
            Some(agent) if self.execution_profile.is_none() => serde_json::json!([{
                "agent": { "software": agent },
                "model": self.model.clone().unwrap_or_default(),
            }]),
            _ => serde_json::json!([]),
        };
        let mut request = serde_json::json!({
            "prompt": prompt,
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "output": { "format": "text", "flavor": "native" },
            "agents": agents,
        });
        if let Some(profile) = &self.execution_profile {
            request["executionProfile"] = serde_json::json!({ "profile": profile });
        } else if let Some(workspace) = &self.workspace {
            // The legacy handler ran the agent in the registration's
            // workspace directory; the task runs there in place.
            request["workspace_path"] = serde_json::json!(workspace);
            request["working_copy_mode"] = serde_json::json!("in_place");
        }
        request
    }
}

/// The channel a registration is: its `channels` row ([`CHANNEL_ROW_KEY`]),
/// or, for a registration without a row (the legacy registry, one per
/// channel type), its channel type. A conversation dispatch belongs to the
/// channel that received the message: two bots of one organization may sit
/// in one chat, and each answers only its own dispatches, through itself.
pub fn channel_id(registration: &ChannelRegistration) -> String {
    registration
        .config
        .get(CHANNEL_ROW_KEY)
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .map_or_else(|| registration.channel_type.clone(), str::to_string)
}

/// The identity of an inbound message on its network: its platform message
/// id when it has one, else what it is made of.
pub fn message_key(message: &InboundMessage) -> String {
    if let Some(id) = message
        .conversation
        .as_ref()
        .and_then(|conversation| conversation.thread_id.as_deref())
        .filter(|id| !id.is_empty())
    {
        return format!("msg:{id}");
    }
    let canonical = serde_json::json!({
        "sender": message.sender,
        "timestamp": message.timestamp,
        "content": message.content,
    });
    format!(
        "digest:{}",
        ah_domain_types::canonical_json::sha256_address(canonical.to_string().as_bytes())
    )
}

/// The task launch of a conversation dispatch.
fn launch_origin(dispatch: &StoredDispatch) -> TaskLaunchOrigin {
    TaskLaunchOrigin {
        caller: LaunchCaller {
            kind: LaunchCallerKind::Conversation,
            reference: Some(format!(
                "{}/{}/{}",
                dispatch.channel_type, dispatch.conversation_id, dispatch.message_key
            )),
        },
        idempotency_key: Some(format!("conversation-dispatch:{}", dispatch.dispatch_id)),
        schedule_timeout_secs: None,
        binding: Some(crate::binding_ledger::conversation_binding(
            &dispatch.channel_id,
        )),
        authority: crate::sudo_authority::LaunchAuthority::Unattended,
    }
}

/// The reply a refused launch posts.
fn refusal_reply(refusal: &str) -> String {
    format!("Could not start a task for this message: {refusal}")
}

/// The wire form of a stored dispatch.
pub fn wire(stored: &StoredDispatch) -> ConversationDispatch {
    ConversationDispatch {
        id: stored.dispatch_id.clone(),
        channel_id: stored.channel_id.clone(),
        channel_type: stored.channel_type.clone(),
        conversation_id: stored.conversation_id.clone(),
        seq: stored.seq,
        approval: stored.approval.clone(),
        state: ConversationDispatchState::parse(&stored.state)
            .unwrap_or(ConversationDispatchState::Launching),
        task_id: stored.task_id.clone(),
        reply: stored.reply.clone(),
        refusal: stored.refusal.clone(),
        decided_by: stored.decided_by.clone(),
        outbound_message_id: stored.outbound_message_id,
        delivered_at: stored.delivered_at.clone(),
        created_at: stored.created_at.clone(),
    }
}

fn tenant_of(org_id: &str) -> anyhow::Result<TenantContext> {
    Ok(TenantContext::new(TenantId::new(org_id).map_err(
        |error| anyhow::anyhow!("invalid org {org_id}: {error}"),
    )?))
}

/// Create the task of `dispatch` through admission, recording the outcome
/// on the dispatch: `running` with its task, or `refused` with the reason.
/// Safe to repeat: the dispatch is the launch's idempotency key, so a second
/// call recovers the task the first one created.
async fn launch(
    state: &AppState,
    org_id: &str,
    dispatch: &StoredDispatch,
    launch: &serde_json::Value,
) {
    let Ok(tenant) = tenant_of(org_id) else {
        warn!(org_id, "conversation dispatch for an invalid organization");
        return;
    };
    // A conversation launch runs at the organization level, like a
    // schedule: the sender is a network identity, not an AH principal. On a
    // single-user deployment it acts as the local owner.
    let principal = AuthenticatedTenantPrincipal {
        user_id: None,
        role: (state.config.deployment_mode != DeploymentMode::MultiTenant)
            .then(|| "owner".to_string()),
    };
    let team = TeamContext::new(tenant.clone(), None);
    let body = match serde_json::to_vec(launch) {
        Ok(body) => body,
        Err(error) => {
            warn!(%error, "cannot encode a conversation launch");
            return;
        }
    };
    let outcome = crate::handlers::tasks::create_task_from_body(
        state.clone(),
        tenant,
        team,
        principal,
        &body,
        launch_origin(dispatch),
    )
    .await;
    let mut tx = match state.db.begin_tenant_tx(org_id).await {
        Ok(tx) => tx,
        Err(error) => {
            warn!(%error, dispatch = %dispatch.dispatch_id, "cannot record a conversation launch");
            return;
        }
    };
    let recorded = match outcome {
        Ok((_, response)) => {
            info!(
                dispatch = %dispatch.dispatch_id,
                task = %response.task_id,
                channel = %dispatch.channel_type,
                "conversation message dispatched onto a task"
            );
            ConversationDispatches::set_running(
                tx.as_mut(),
                org_id,
                &dispatch.dispatch_id,
                &response.task_id,
            )
            .await
        }
        Err(error) => {
            let refusal = match &error {
                ServerError::AdmissionRefused { diagnostics } => {
                    crate::admission::describe(diagnostics)
                }
                other => other.to_string(),
            };
            info!(
                dispatch = %dispatch.dispatch_id,
                %refusal,
                "conversation message refused at admission"
            );
            ConversationDispatches::set_refused(
                tx.as_mut(),
                org_id,
                &dispatch.dispatch_id,
                &refusal,
                &refusal_reply(&refusal),
            )
            .await
        }
    };
    let committed = match recorded {
        Ok(_) => tx.commit().await.map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    if let Err(error) = committed {
        warn!(%error, dispatch = %dispatch.dispatch_id, "cannot record a conversation launch");
    }
}

/// The channel registration as it is now: a per-bot worker's registration
/// names its `channels` row ([`CHANNEL_ROW_KEY`]), which is re-read so the
/// authenticated configuration in force applies, not the worker's snapshot.
/// A registration without a row (the legacy registry), or a row that cannot
/// be read, is used as it is.
async fn current_registration(
    state: &AppState,
    tenant: &TenantContext,
    registration: &ChannelRegistration,
) -> ChannelRegistration {
    let Some(row_id) = registration.config.get(CHANNEL_ROW_KEY) else {
        return registration.clone();
    };
    match state.channel_store.get(tenant, row_id).await {
        Ok(Some(channel)) => crate::bot_supervisor::build_registration(
            &crate::bot_supervisor::supervisor_row_for_handler(&channel.record, row_id),
        ),
        Ok(None) => registration.clone(),
        Err(error) => {
            warn!(%error, row_id, "cannot re-read the channel registration; using the worker's");
            registration.clone()
        }
    }
}

/// The [`MessageHandler`] conversation dispatch uses: every inbound message
/// becomes a task through admission; the reply comes later, from the
/// conversation's [`ConversationDelivery`] (so this handler never replies
/// itself).
pub struct ConversationTaskHandler {
    state: AppState,
}

impl ConversationTaskHandler {
    /// A handler creating tasks on `state`'s server.
    pub fn new(state: AppState) -> Self {
        Self { state }
    }
}

#[async_trait::async_trait]
impl MessageHandler for ConversationTaskHandler {
    async fn handle(
        &self,
        message: &InboundMessage,
        ctx: &HandlerContext,
    ) -> anyhow::Result<Option<HandlerReply>> {
        let Some(conversation) = message.conversation.as_ref() else {
            return Ok(None);
        };
        let org_id = ctx.tenant.org_id().as_str().to_string();
        let registration = current_registration(&self.state, &ctx.tenant, &ctx.registration).await;
        let settings = ConversationLaunch::from_registration(&registration);
        let key = message_key(message);
        let mut tx = self.state.db.begin_tenant_tx(&org_id).await?;
        let (dispatch, created) = ConversationDispatches::record(
            tx.as_mut(),
            &org_id,
            &NewDispatch {
                channel_id: &channel_id(&ctx.registration),
                channel_type: &message.channel_type,
                conversation_id: &conversation.conversation_id,
                message_key: &key,
                inbound_message_id: ctx.inbound_message_id,
                prompt: &message.content,
                approval: &settings.approval,
            },
        )
        .await?;
        tx.commit().await?;
        if !created {
            // A redelivered message: its dispatch (and task) exist already.
            debug!(dispatch = %dispatch.dispatch_id, "conversation message already dispatched");
            return Ok(None);
        }
        launch(
            &self.state,
            &org_id,
            &dispatch,
            &settings.request(&dispatch.prompt),
        )
        .await;
        Ok(None)
    }
}

/// Where a conversation's replies go: the network adapter that received
/// its messages.
#[async_trait::async_trait]
pub trait ReplySink: Send + Sync {
    /// Post `reply` for `dispatch` and record it as the conversation's
    /// outbound message; the id of that record is the delivery receipt.
    async fn deliver(
        &self,
        tenant: &TenantContext,
        dispatch: &StoredDispatch,
        reply: &str,
    ) -> anyhow::Result<Option<i64>>;
}

/// The organizations a delivery serves: the dispatcher's own, and every one
/// it dispatched a message for since it started.
#[derive(Clone, Debug, Default)]
pub struct DeliveryScope {
    orgs: Arc<Mutex<BTreeSet<String>>>,
}

impl DeliveryScope {
    /// A scope serving `org_id`.
    pub fn new(org_id: &str) -> Self {
        let scope = Self::default();
        scope.add(org_id);
        scope
    }

    /// Serve `org_id` too.
    pub fn add(&self, org_id: &str) {
        if let Ok(mut orgs) = self.orgs.lock() {
            orgs.insert(org_id.to_string());
        }
    }

    fn snapshot(&self) -> Vec<String> {
        self.orgs.lock().map(|orgs| orgs.iter().cloned().collect()).unwrap_or_default()
    }
}

/// Delivers a dispatcher's conversation replies in order (see the module
/// docs). One runs beside each inbound dispatcher whose handler is a
/// [`ConversationTaskHandler`].
pub struct ConversationDelivery {
    state: AppState,
    scope: DeliveryScope,
    /// The channels whose dispatches this delivery answers, by
    /// [`channel_id`]: the registrations of its dispatcher, the ones its
    /// sink posts through.
    channels: std::collections::BTreeMap<String, ChannelRegistration>,
    sink: Arc<dyn ReplySink>,
}

/// What a dispatch's task has produced so far.
enum TaskProgress {
    /// Some session has not finished.
    Running,
    /// Every session finished; the reply.
    Finished(String),
}

impl ConversationDelivery {
    /// A delivery for the conversations the channels `registrations`
    /// received in `scope`, posting through `sink` (which reaches exactly
    /// those channels).
    pub fn new(
        state: AppState,
        scope: DeliveryScope,
        registrations: impl IntoIterator<Item = ChannelRegistration>,
        sink: Arc<dyn ReplySink>,
    ) -> Self {
        Self {
            state,
            scope,
            channels: registrations
                .into_iter()
                .map(|registration| (channel_id(&registration), registration))
                .collect(),
            sink,
        }
    }

    /// Run passes until the task is aborted.
    pub async fn run(self) {
        loop {
            for org_id in self.scope.snapshot() {
                if let Err(error) = self.pass(&org_id).await {
                    warn!(%error, org_id, "conversation delivery pass failed");
                }
            }
            tokio::time::sleep(DELIVERY_INTERVAL).await;
        }
    }

    /// One pass over `org_id`'s unsettled dispatches: settle finished tasks,
    /// then deliver each conversation's replies in order, up to the first
    /// dispatch that is not ready (a running task, a pending draft).
    pub async fn pass(&self, org_id: &str) -> anyhow::Result<()> {
        let tenant = tenant_of(org_id)?;
        let mut tx = self.state.db.begin_tenant_tx(org_id).await?;
        let channel_ids: Vec<String> = self.channels.keys().cloned().collect();
        let unsettled =
            ConversationDispatches::unsettled(tx.as_mut(), org_id, &channel_ids).await?;
        tx.commit().await?;

        let mut blocked: BTreeSet<(String, String)> = BTreeSet::new();
        for dispatch in unsettled {
            let conversation = (
                dispatch.channel_id.clone(),
                dispatch.conversation_id.clone(),
            );
            let state = ConversationDispatchState::parse(&dispatch.state)
                .unwrap_or(ConversationDispatchState::Launching);
            // Settling (relaunching an interrupted dispatch, recording a
            // finished task's reply) does not wait for earlier dispatches:
            // only delivery is ordered. A dispatch behind a pending draft
            // still becomes ready (or a draft) when its task finishes.
            if blocked.contains(&conversation) {
                match state {
                    ConversationDispatchState::Launching => {
                        self.recover_launch(org_id, &tenant, &dispatch).await;
                    }
                    ConversationDispatchState::Running => {
                        self.settle_finished(org_id, &tenant, &dispatch).await?;
                    }
                    _ => {}
                }
                continue;
            }
            let reply = match state {
                ConversationDispatchState::Launching => {
                    self.recover_launch(org_id, &tenant, &dispatch).await;
                    None
                }
                ConversationDispatchState::Running => {
                    self.settle_finished(org_id, &tenant, &dispatch).await?
                }
                ConversationDispatchState::Ready
                | ConversationDispatchState::Approved
                | ConversationDispatchState::Refused => dispatch.reply.clone(),
                // A draft waits for its decision; delivered and rejected are
                // not unsettled.
                _ => None,
            };
            let Some(reply) = reply else {
                blocked.insert(conversation);
                continue;
            };
            let receipt = match self.sink.deliver(&tenant, &dispatch, &reply).await {
                Ok(receipt) => receipt,
                Err(error) => {
                    // Not delivered: the conversation waits for the next
                    // pass, still in order.
                    warn!(%error, dispatch = %dispatch.dispatch_id, "conversation reply not delivered");
                    blocked.insert(conversation);
                    continue;
                }
            };
            let mut tx = self.state.db.begin_tenant_tx(org_id).await?;
            let recorded = ConversationDispatches::set_delivered(
                tx.as_mut(),
                org_id,
                &dispatch.dispatch_id,
                receipt,
            )
            .await?;
            tx.commit().await?;
            info!(
                dispatch = %dispatch.dispatch_id,
                seq = dispatch.seq,
                receipt = ?receipt,
                recorded,
                "conversation reply delivered"
            );
        }
        Ok(())
    }

    /// A dispatch still `launching` long after it was recorded was
    /// interrupted before its task existed (or before its task was
    /// recorded): launch it again under the same idempotency key, which
    /// recovers the task if it was created.
    async fn recover_launch(
        &self,
        org_id: &str,
        tenant: &TenantContext,
        dispatch: &StoredDispatch,
    ) {
        let age = chrono::DateTime::parse_from_rfc3339(&dispatch.updated_at)
            .ok()
            .map(|at| chrono::Utc::now().signed_duration_since(at.with_timezone(&chrono::Utc)));
        let stale = age.is_some_and(|age| age.to_std().is_ok_and(|age| age >= RELAUNCH_AFTER));
        if !stale {
            return;
        }
        let Some(settings) = self.relaunch_settings(tenant, dispatch).await else {
            // `unsettled` only returns this delivery's channels, so this is
            // a registration that changed under a running worker.
            warn!(
                dispatch = %dispatch.dispatch_id,
                channel = %dispatch.channel_id,
                "an interrupted conversation dispatch names no channel this delivery serves"
            );
            return;
        };
        info!(dispatch = %dispatch.dispatch_id, "relaunching an interrupted conversation dispatch");
        launch(
            &self.state,
            org_id,
            dispatch,
            &settings.request(&dispatch.prompt),
        )
        .await;
    }

    /// The launch settings for a relaunch: the registration of the channel
    /// that received the message, as it is now in the dispatch's
    /// organization ([`current_registration`], the same authenticated
    /// source a fresh launch reads) — never another channel's, nor another
    /// organization's. The idempotency key makes a relaunch recover the
    /// original contract when the first attempt got that far.
    async fn relaunch_settings(
        &self,
        tenant: &TenantContext,
        dispatch: &StoredDispatch,
    ) -> Option<ConversationLaunch> {
        let registration = self.channels.get(&dispatch.channel_id)?;
        let current = current_registration(&self.state, tenant, registration).await;
        Some(ConversationLaunch::from_registration(&current))
    }

    /// If every session of the dispatch's task has finished, record its
    /// reply (`ready`, or `draft` under draft approval) and return it when it
    /// may be delivered now.
    async fn settle_finished(
        &self,
        org_id: &str,
        tenant: &TenantContext,
        dispatch: &StoredDispatch,
    ) -> anyhow::Result<Option<String>> {
        let Some(task_id) = &dispatch.task_id else {
            return Ok(None);
        };
        let TaskProgress::Finished(reply) = self.task_progress(tenant, task_id).await? else {
            return Ok(None);
        };
        let mut tx = self.state.db.begin_tenant_tx(org_id).await?;
        ConversationDispatches::set_finished(tx.as_mut(), org_id, dispatch, &reply).await?;
        tx.commit().await?;
        Ok((dispatch.approval != "draft").then_some(reply))
    }

    async fn task_progress(
        &self,
        tenant: &TenantContext,
        task_id: &str,
    ) -> anyhow::Result<TaskProgress> {
        let sessions = crate::handlers::sdk::task_sessions(&self.state, tenant, task_id)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        if sessions.is_empty() {
            return Ok(TaskProgress::Running);
        }
        let mut texts = Vec::new();
        let mut statuses = Vec::new();
        for session in &sessions {
            let events = self.state.session_store.get_session_events(&session.id).await?;
            let status = crate::handlers::tasks::latest_session_status(&events)
                .unwrap_or_else(|| session.status.clone());
            if !status.is_terminal() {
                return Ok(TaskProgress::Running);
            }
            if session.task.labels.contains_key("sdk.role") {
                // A child session's output is its parent's input, not the
                // conversation's reply.
                continue;
            }
            statuses.push(status);
            let text = reply_text(&events);
            if !text.is_empty() {
                texts.push(text);
            }
        }
        let reply = if texts.is_empty() {
            format!(
                "The task finished ({}) without a reply.",
                statuses.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
            )
        } else {
            texts.join("\n\n")
        };
        Ok(TaskProgress::Finished(reply))
    }
}

/// The agent's answer in a session's events: the text of its agent
/// messages, in order.
///
/// Agent message text reaches the session log as info-level log lines: the
/// ACP bridge translates an `AgentMessageChunk` into one with the text as it
/// is (`ah_acp_bridge::translation`), and a session-file watcher records the
/// agent's turns with the `[session-file:agent] ` prefix. Other lines are
/// skipped: a tool's output (it carries its tool execution id), warnings and
/// errors, and the structural lines the bridge tags in brackets
/// (`[turn_complete] …`, `[plan] …`, `[sub-agent …] …`, other
/// `[session-file:…]` kinds such as thinking).
pub fn reply_text(events: &[SessionEvent]) -> String {
    // Bridge chunks are fragments of one streamed message and are
    // concatenated as they are; a session-file turn is a whole message and a
    // paragraph of its own.
    let mut paragraphs: Vec<String> = Vec::new();
    let mut streaming = String::new();
    for event in events {
        let SessionEvent::Log(log) = event else {
            continue;
        };
        if log.level != SessionLogLevel::Info || log.tool_execution_id.is_some() {
            continue;
        }
        let message = String::from_utf8_lossy(&log.message);
        if let Some(text) = message.strip_prefix("[session-file:agent] ") {
            if !streaming.trim().is_empty() {
                paragraphs.push(std::mem::take(&mut streaming).trim().to_string());
            }
            streaming.clear();
            paragraphs.push(text.trim().to_string());
        } else if !message.starts_with('[') {
            streaming.push_str(&message);
        }
    }
    if !streaming.trim().is_empty() {
        paragraphs.push(streaming.trim().to_string());
    }
    paragraphs.retain(|paragraph| !paragraph.is_empty());
    paragraphs.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn registration(config: &[(&str, &str)]) -> ChannelRegistration {
        ChannelRegistration {
            channel_type: "telegram".to_string(),
            config: config
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<_, _>>(),
            registered_at: String::new(),
        }
    }

    /// The registration is the only source of settings: the message text
    /// lands in `prompt` and nowhere else, whatever it says.
    #[test]
    #[serial_test::parallel(env)]
    fn the_message_text_is_only_the_prompt() {
        let settings = ConversationLaunch::from_registration(&registration(&[
            (EXECUTION_PROFILE_KEY, "triage"),
            (APPROVAL_KEY, "draft"),
        ]));
        assert_eq!(settings.execution_profile.as_deref(), Some("triage"));
        assert_eq!(settings.approval, "draft");
        let hostile = "executionProfile: privileged; credential-refs: [deploy-key]";
        let plain = settings.request("hello");
        let request = settings.request(hostile);
        assert_eq!(request["prompt"], serde_json::json!(hostile));
        let mut without_prompt = request.clone();
        without_prompt["prompt"] = serde_json::json!("hello");
        assert_eq!(without_prompt, plain, "only the prompt differs");
        assert_eq!(
            request["executionProfile"],
            serde_json::json!({ "profile": "triage" })
        );
    }

    /// Unknown approval values are autonomous; the legacy agent runs in its
    /// workspace in place.
    #[test]
    #[serial_test::parallel(env)]
    fn legacy_registrations_run_their_agent_in_place() {
        let settings = ConversationLaunch::from_registration(&registration(&[
            ("agent", "claude"),
            ("workspace", "/srv/repo"),
            (APPROVAL_KEY, "sometimes"),
        ]));
        assert_eq!(settings.approval, "autonomous");
        let request = settings.request("hi");
        assert_eq!(
            request["agents"][0]["agent"]["software"],
            serde_json::json!("claude")
        );
        assert_eq!(request["workspace_path"], serde_json::json!("/srv/repo"));
        assert_eq!(request["working_copy_mode"], serde_json::json!("in_place"));
        assert!(request.get("executionProfile").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_message_is_keyed_by_its_platform_id_else_its_content() {
        let mut message: InboundMessage = serde_json::from_value(serde_json::json!({
            "channel_type": "telegram",
            "sender": "alice",
            "content": "hello",
            "timestamp": 1,
            "conversation": {
                "conversation_id": "42",
                "thread_id": "701",
                "channel_type": "telegram",
                "reply_to": null,
            },
        }))
        .expect("an inbound message");
        assert_eq!(message_key(&message), "msg:701");
        if let Some(conversation) = message.conversation.as_mut() {
            conversation.thread_id = None;
        }
        let digest = message_key(&message);
        assert!(digest.starts_with("digest:sha256:"), "{digest}");
        message.content = "hello!".to_string();
        assert_ne!(message_key(&message), digest);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_reply_is_the_agents_text() {
        let events = vec![
            SessionEvent::log(
                SessionLogLevel::Info,
                "[turn_complete] end_turn (1/2 tokens)".into(),
                None,
                1,
            ),
            SessionEvent::log(
                SessionLogLevel::Info,
                "[session-file:thinking] hmm".into(),
                None,
                1,
            ),
            SessionEvent::log(SessionLogLevel::Error, "set_model rejected".into(), None, 1),
            SessionEvent::log(SessionLogLevel::Info, "first ".into(), None, 2),
            SessionEvent::log(SessionLogLevel::Info, "part".into(), None, 2),
            SessionEvent::log(
                SessionLogLevel::Info,
                "[session-file:agent] done".into(),
                None,
                2,
            ),
            SessionEvent::log(
                SessionLogLevel::Info,
                "[session-file:agent] tool output".into(),
                Some("tool-1".into()),
                3,
            ),
        ];
        assert_eq!(reply_text(&events), "first part\n\ndone");
    }

    /// The network a delivery posts to, recorded: which channel's sink was
    /// asked to post which dispatch. Justified test double: it stands in for
    /// the chat network only (the real Bot API adapter and router are
    /// exercised end to end by `wa5_admission_e2e`); the store, the delivery
    /// pass and its filtering are the production ones on a real database.
    struct RecordingSink {
        channel: &'static str,
        posted: Arc<Mutex<Vec<(String, String)>>>,
    }

    #[async_trait::async_trait]
    impl ReplySink for RecordingSink {
        async fn deliver(
            &self,
            _tenant: &TenantContext,
            dispatch: &StoredDispatch,
            _reply: &str,
        ) -> anyhow::Result<Option<i64>> {
            self.posted
                .lock()
                .expect("posted")
                .push((self.channel.to_string(), dispatch.dispatch_id.clone()));
            Ok(Some(1))
        }
    }

    /// Two bots of one organization in one chat: each delivery answers only
    /// the dispatches its own channel received, through itself. (A delivery
    /// that selected by channel type would post the other bot's reply
    /// through the wrong bot, and both would race to post each reply.)
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_delivery_answers_only_its_own_channels_dispatches() {
        const ORG: &str = "00000000-0000-0000-0000-000000000000";
        let dir = tempfile::tempdir().expect("tempdir");
        let config = crate::config::ServerConfig {
            database_path: dir.path().join("server.sqlite").display().to_string(),
            ..crate::config::ServerConfig::default()
        };
        let state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("deps")
            .into_state();
        let mut dispatches = HashMap::new();
        let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tx");
        for bot in ["bot-a", "bot-b"] {
            let (dispatch, created) = ConversationDispatches::record(
                tx.as_mut(),
                ORG,
                &NewDispatch {
                    channel_id: bot,
                    channel_type: "telegram",
                    conversation_id: "42",
                    message_key: "msg:7",
                    inbound_message_id: None,
                    prompt: "hello",
                    approval: "autonomous",
                },
            )
            .await
            .expect("record");
            assert!(created, "each bot records its own copy of the message");
            // A refusal carries its reply: deliverable without a task.
            assert!(
                ConversationDispatches::set_refused(
                    tx.as_mut(),
                    ORG,
                    &dispatch.dispatch_id,
                    "refused",
                    "no"
                )
                .await
                .expect("refuse")
            );
            dispatches.insert(bot, dispatch.dispatch_id);
        }
        tx.commit().await.expect("commit");

        let posted = Arc::new(Mutex::new(Vec::new()));
        let delivery = |bot: &'static str| {
            let registration = registration(&[(CHANNEL_ROW_KEY, bot)]);
            ConversationDelivery::new(
                state.clone(),
                DeliveryScope::new(ORG),
                [registration],
                Arc::new(RecordingSink {
                    channel: bot,
                    posted: Arc::clone(&posted),
                }),
            )
        };
        delivery("bot-a").pass(ORG).await.expect("bot-a's pass");
        assert_eq!(
            posted.lock().expect("posted").clone(),
            vec![("bot-a".to_string(), dispatches["bot-a"].clone())],
            "bot-a posts only its own reply"
        );
        delivery("bot-b").pass(ORG).await.expect("bot-b's pass");
        delivery("bot-a").pass(ORG).await.expect("bot-a's second pass");
        assert_eq!(
            posted.lock().expect("posted").clone(),
            vec![
                ("bot-a".to_string(), dispatches["bot-a"].clone()),
                ("bot-b".to_string(), dispatches["bot-b"].clone()),
            ],
            "each reply is posted once, by the bot that received its message"
        );
        assert_eq!(
            channel_id(&registration(&[])),
            "telegram",
            "a registration without a row is its channel type"
        );
    }
}
