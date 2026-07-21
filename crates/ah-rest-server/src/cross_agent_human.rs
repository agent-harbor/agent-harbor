// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human-recipient delivery for Cross-Agent and Human Messaging (Session-Sharing
//! **M3**).
//!
//! When a cross-agent message resolves to a **person** (a `by_role` /
//! `by_responsibility` recipient), it is delivered on their bound channel via
//! [Notification Routing](../../ah_notification_routing/index.html) — the
//! outbound dual of the inbound External-Conversation-Routing path — and their
//! reply returns into the requesting session as an attributed
//! [`ParticipantKind::ChannelParticipant`] (reusing M2's channel-participant
//! attribution).
//!
//! This module is the **bridge** between the pure directory/policy layer
//! ([`ah_rest_api_contract::cross_agent_messaging`]) and the real
//! `ah-notification-routing` crate:
//!
//! - [`human_message_request`] builds the real [`NewNotification`] the
//!   notification router publishes (and `publish_and_await`s when the send is
//!   `--await`), targeting the resolved person on their org role / user id.
//! - [`human_reply_participant`] maps the person's reply back to the
//!   [`Participant`] the reply is delivered *as* into the requesting session via
//!   the M0 `Session::deliver_as` path.
//!
//! ## What is wired vs. the server-integration seam
//!
//! The notification **model + sinks + await registry are real** (see the tests,
//! which publish through a real `Sink`). Standing up the DB-backed
//! `BasicNotificationRouter` inside the per-session cross-agent handler — so the
//! publish + `publish_and_await` run against the persistent store — is the
//! server-integration seam this bridge feeds; the reply-return path is already
//! fully real via `Session::deliver_as`.

use std::path::Path;

use ah_domain_types::executor_features::FeatureName;
use ah_local_db::{ExecutorFeaturesStore, TaskId, TenantContext};
use ah_notification_routing::model::{
    ContentFormat, NewNotification, NotificationKind, NotificationPayload, NotificationRecipient,
    NotificationSource, Urgency,
};
use ah_notification_routing::{
    BasicNotificationRouter, NotificationRouter, ResponsePayload, RouterError,
};
use ah_rest_api_contract::cross_agent_messaging::{
    AutonomyLevel, CapabilityAgent, CrossAgentRequest, Directory, HoldReason, MessagePolicyInput,
    OrgMember, PolicyDecision, RecipientDescriptor, ResolvedRecipient, ResolvedTarget, TaskPeer,
    evaluate_message_policy, human_reply_sender, peer_agent_sender, resolve_await_timeout,
};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{Participant, ParticipantTrust};
use ah_running_agent::SessionDeliverer;
use axum::Json;
use axum::http::{HeaderMap, StatusCode};

use crate::auth::Claims;
use crate::error::{ServerError, ServerResult};
use crate::handlers::sessions::require_tenant_session;
use crate::session_delivery::deliver_to_session_as;
use crate::state::AppState;

/// The tenant a cross-agent human notification is scoped to. In the OSS server
/// this is the single-tenant identity; the hosted platform supplies the real
/// tenant id.
pub const DEFAULT_TENANT: &str = "default";

/// Build the Notification-Routing publish request for a cross-agent message to a
/// **human** recipient. Targets the person by org role (fan-out, first-to-respond
/// wins) when the resolution carried a role, else by their AH user id. The
/// requester's message rides in the payload body; `correlation_id` ties the
/// person's reply back to the parked request.
///
/// Returns `None` when the resolved recipient is not a human (an agent recipient
/// takes the `Session::deliver_as` path instead).
pub fn human_message_request(
    from_session: &str,
    from_display: &str,
    recipient: &ResolvedRecipient,
    body: &str,
    correlation_id: &str,
) -> Option<NewNotification> {
    let (ah_user_id, role) = match &recipient.target {
        ResolvedTarget::Human {
            ah_user_id, role, ..
        } => (ah_user_id.clone(), role.clone()),
        ResolvedTarget::AgentSession { .. } => return None,
    };

    // Prefer role-based fan-out (the escalation chain's first reachable person
    // wins), else address the specific user.
    let notif_recipient = match role {
        Some(role) => NotificationRecipient::Role {
            tenant_id: DEFAULT_TENANT.to_string(),
            role,
        },
        None => NotificationRecipient::User(ah_user_id),
    };

    Some(NewNotification {
        recipient: notif_recipient,
        kind: NotificationKind::FeedbackRequest,
        urgency: Urgency::Medium,
        source: NotificationSource::Automation {
            session_id: from_session.to_string(),
            script: "cross_agent_message".to_string(),
        },
        payload: NotificationPayload {
            title: format!("Message from {from_display}"),
            body: Some(body.to_string()),
            body_format: ContentFormat::Text,
            attachments: vec![],
            extras: serde_json::json!({
                "cross_agent": true,
                "from_session": from_session,
                "from_display": from_display,
            }),
        },
        expect_response: true,
        response_schema: None,
        expires_at: None,
        correlation_id: Some(correlation_id.to_string()),
        idempotency_key: None,
    })
}

/// Map a human recipient's reply to the [`Participant`] it is delivered *as* into
/// the requesting session — an attributed [`ParticipantKind::ChannelParticipant`]
/// on the channel the reply came back on. A reply under the person's org role is
/// `Trusted` (their words carry their role's authority), per
/// `Cross-Agent-Messaging.md` §"Trust framing".
pub fn human_reply_participant(recipient: &ResolvedRecipient, reply_body: &str) -> Participant {
    let _ = reply_body; // body is delivered separately; participant is the sender identity
    match &recipient.target {
        ResolvedTarget::Human {
            ah_user_id,
            channel,
            ..
        } => human_reply_sender(
            Some(ah_user_id.clone()),
            &recipient.display_name,
            channel.clone(),
            ParticipantTrust::Trusted,
        ),
        // Not a human — fall back to an untrusted channel participant so a
        // mis-routed reply is never treated as trusted instructions.
        ResolvedTarget::AgentSession { .. } => human_reply_sender(
            None,
            &recipient.display_name,
            None,
            ParticipantTrust::Untrusted,
        ),
    }
}

// ---------------------------------------------------------------------------
// The server-side cross-agent handler (Session-Sharing M3 server integration)
// ---------------------------------------------------------------------------
//
// ## Authorization is sourced from the authenticated principal, never headers
//
// The requester's granted request categories are resolved server-side from the
// validated JWT [`Claims`] via [`AppState::grantee_resolver`] +
// the session workspace's `.ah/org/org.toml` — NOT from any request header. A
// client cannot self-certify its authority (the historical granted-categories /
// acting-user-id request-header seam is deleted). Identity for reply attribution
// is `claims.sub`.

/// Optional display name the outbound peer message is attributed *as*
/// (`[from: <display> (agent)]`). This is **cosmetic** attribution only — it
/// carries no authority. Falls back to the principal's `sub`, then the session
/// id.
const HDR_FROM_DISPLAY: &str = "x-ah-from-display";
/// The requester's autonomy level (`high` / `medium` / `low`), deciding the
/// `--await` timeout fallback. Not an authorization input.
const HDR_AUTONOMY: &str = "x-ah-autonomy";

/// Upper bound on a `--await` human reply before the autonomy fallback runs.
const DEFAULT_AWAIT_SECS: i64 = 30;

/// Per-session `cross_agent_message` budget the runaway guard draws down as the
/// chain deepens (a real, decreasing value — not a hardcoded `100`).
const CROSS_AGENT_MESSAGE_BUDGET: u32 = 64;
/// The chain depth cap: an agent→agent→… loop this deep is rejected.
const MAX_CHAIN_DEPTH: u32 = 16;
/// The per-hop fan-out cap: resolving to this many recipients at once is a
/// runaway and is rejected.
const MAX_FANOUT: u32 = 16;

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn autonomy_from_headers(headers: &HeaderMap) -> AutonomyLevel {
    match header_value(headers, HDR_AUTONOMY).map(str::to_ascii_lowercase).as_deref() {
        Some("high") => AutonomyLevel::High,
        Some("low") => AutonomyLevel::Low,
        // Medium is the safe default: an unanswered await escalates to the Manager.
        _ => AutonomyLevel::Medium,
    }
}

/// The display name the outbound message is attributed *as*: the cosmetic
/// `x-ah-from-display` header if present, else the authenticated principal's
/// `sub` (the real identity), else the session id.
fn from_display(headers: &HeaderMap, principal: Option<&Claims>, from_session: &str) -> String {
    header_value(headers, HDR_FROM_DISPLAY)
        .map(str::to_string)
        .or_else(|| principal.map(|c| c.sub.clone()))
        .unwrap_or_else(|| from_session.to_string())
}

/// The response the CLI `HttpMessageDispatcher` parses: the resolved recipients
/// (display summaries) and, when `--await` produced one, the reply body.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CrossAgentResponse {
    /// The correlation id tying a reply back to the request.
    pub correlation_id: String,
    /// The resolved recipients (display summaries), for user-facing confirmation.
    pub resolved: Vec<String>,
    /// The awaited reply body, when `--await` was set and a reply arrived.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// A human-readable note about the policy decision + dispatch outcome.
    pub note: String,
    /// The policy decision label (`deliver` / `hold` / `reject` / `no_recipient`).
    pub decision: String,
}

/// Extract a plain-text reply body from a resolved notification response.
fn response_text(resp: &ResponsePayload) -> String {
    match resp {
        ResponsePayload::Text { value } => value.clone(),
        ResponsePayload::Boolean { value } => value.to_string(),
        ResponsePayload::Structured { value } => value.to_string(),
        ResponsePayload::Acknowledge => "acknowledged".to_string(),
        _ => "acknowledged".to_string(),
    }
}

/// A session in a terminal status is not reachable for delivery.
fn is_terminal_status(status: &str) -> bool {
    matches!(
        status.to_ascii_lowercase().as_str(),
        "completed" | "failed" | "cancelled" | "canceled" | "stopped"
    )
}

/// Snapshot the recipient [`Directory`] from the live sources, without
/// introducing any parallel registry:
///
/// 1. **Task-DAG peers** — the requester session's task (`sessions.task_id`) and
///    its co-sessions (`list_by_task`), minus the requester itself.
/// 2. **Capability agents** — for a `by_capability` descriptor, the executors
///    advertising the queried feature, each resolved to an *actual running
///    session* for that executor (see [`snapshot_capability_agents`]).
/// 3. **Org members** — every `[[people]]` entry from the session workspace's
///    `.ah/org/org.toml` (`ah_org_context::load_for_workspace`), projected into
///    [`OrgMember`] entries. This is dev's org-context seam — NOT a header and
///    NOT a bespoke resolver method.
///
/// Each source is optional: a missing DB task link, no advertising executors, or
/// no org context simply yields a smaller directory (OSS-graceful).
async fn snapshot_directory(
    state: &AppState,
    tenant_ctx: &TenantContext,
    requester_session_id: &str,
    workspace_root: &Path,
    descriptor: &RecipientDescriptor,
) -> Directory {
    let mut directory = Directory {
        task_peers: snapshot_task_peers(state, tenant_ctx, requester_session_id).await,
        org_members: snapshot_org_members(workspace_root),
        ..Directory::default()
    };

    if let RecipientDescriptor::ByCapability { query } = descriptor {
        directory.capability_agents =
            snapshot_capability_agents(state, tenant_ctx, &query.key, &query.value).await;
    }

    directory
}

/// Project the requester session's task co-sessions to [`TaskPeer`]s.
async fn snapshot_task_peers(
    state: &AppState,
    tenant_ctx: &TenantContext,
    requester_session_id: &str,
) -> Vec<TaskPeer> {
    use ah_local_db::models::SessionStore as DbSessionStore;
    let store = DbSessionStore::new(state.db.pool(), tenant_ctx);
    let task_id = match store.get(requester_session_id).await {
        Ok(Some(record)) => record.task_id,
        _ => None,
    };
    let Some(task_id) = task_id.filter(|t| !t.is_empty()) else {
        return Vec::new();
    };
    let records = store.list_by_task(&TaskId(task_id)).await.unwrap_or_default();
    records
        .into_iter()
        .filter(|record| record.id != requester_session_id)
        .map(|record| TaskPeer {
            session_id: record.id.clone(),
            display_name: record.role.clone().unwrap_or_else(|| record.id.clone()),
            reachable: !is_terminal_status(&record.status),
        })
        .collect()
}

/// Project the session workspace's org context `[[people]]` into [`OrgMember`]s.
///
/// **Directory `org_members` source (mandate B):** dev has no
/// `org_authority_resolver.org_members()` seam; org members come from the session
/// workspace's `.ah/org/org.toml` loaded via
/// [`ah_org_context::load_for_workspace`] — the same configuration the
/// [`crate::grantee_resolver::DefaultGranteeResolver`] authorizes against. No
/// request header is consulted. A missing / unreadable org file yields no org
/// members (OSS-graceful).
fn snapshot_org_members(workspace_root: &Path) -> Vec<OrgMember> {
    let Ok(Some(org)) = ah_org_context::load_for_workspace(workspace_root) else {
        return Vec::new();
    };
    org.people
        .iter()
        .map(|person| {
            let ah_user_id = person
                .ah_user_ids
                .as_ref()
                .and_then(|ids| ids.first().cloned())
                .unwrap_or_else(|| person.id.clone());
            // The person's first bound channel platform (`slack`, `telegram`, …),
            // the channel Notification Routing reaches them on.
            let channel = person.chat.as_ref().and_then(|c| c.keys().next().cloned());
            OrgMember {
                ah_user_id,
                display_name: person.name.clone().unwrap_or_else(|| person.id.clone()),
                roles: person.roles.clone(),
                responsibilities: Vec::new(),
                channel,
                reachable: true,
            }
        })
        .collect()
}

/// Snapshot executors advertising the queried capability as [`CapabilityAgent`]s,
/// each resolved to an **actual running session** for that executor.
///
/// **Bug-fix 3 (capability id conflation):**
/// [`ExecutorFeaturesStore::find_executors_by_feature`] returns *executor* ids.
/// The WS7 version put those directly into [`CapabilityAgent::session_id`], so a
/// "deliver to a capability agent" could target a non-session (an executor id
/// that is not a session). Here each advertising executor is resolved to a real,
/// non-terminal session via [`resolve_executor_to_running_session`]; an executor
/// with no running session is **skipped** (never mis-delivered).
async fn snapshot_capability_agents(
    state: &AppState,
    tenant_ctx: &TenantContext,
    key: &str,
    value: &str,
) -> Vec<CapabilityAgent> {
    let Ok(feature_name) = FeatureName::new(format!("{key}.{value}")) else {
        return Vec::new();
    };
    let store = ExecutorFeaturesStore::new(state.db.pool());
    let executor_ids =
        store.find_executors_by_feature(&feature_name, true).await.unwrap_or_default();
    let mut agents = Vec::with_capacity(executor_ids.len());
    for executor_id in executor_ids {
        let Some(session_id) =
            resolve_executor_to_running_session(state, tenant_ctx, &executor_id).await
        else {
            // No running session for this executor → it is not a deliverable
            // recipient. Skip it rather than routing to the bare executor id.
            continue;
        };
        let features = store.list_for_executor(&executor_id).await.unwrap_or_default();
        agents.push(CapabilityAgent {
            session_id,
            display_name: executor_id,
            features,
            reachable: true,
        });
    }
    agents
}

/// Resolve an advertising executor id to an actual, non-terminal **session** id
/// (bug-fix 3). Returns `None` when the executor has no running session, so a
/// capability match with no live session is dropped rather than mis-delivered.
async fn resolve_executor_to_running_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    executor_id: &str,
) -> Option<String> {
    use ah_local_db::models::SessionStore as DbSessionStore;
    let store = DbSessionStore::new(state.db.pool(), tenant_ctx);
    // (a) The executor id is itself a running session (the self-hosted /
    //     capability-advertising-session case): use it directly.
    if let Ok(Some(record)) = store.get(executor_id).await {
        if !is_terminal_status(&record.status) {
            return Some(record.id);
        }
    }
    // (b) Otherwise, find a running session placed on this executor via the
    //     hosted executor-assignment table.
    let assigned: Vec<(String,)> = sqlx::query_as(
        "SELECT session_id FROM hosted_executor_assignments \
         WHERE executor_id = ? AND status IN ('assigned', 'running')",
    )
    .bind(executor_id)
    .fetch_all(state.db.pool())
    .await
    .unwrap_or_default();
    for (session_id,) in assigned {
        if let Ok(Some(record)) = store.get(&session_id).await {
            if !is_terminal_status(&record.status) {
                return Some(record.id);
            }
        }
    }
    None
}

/// The M3 server-side cross-agent handler: bind the pure directory/policy layer
/// to live data and dispatch on the resolved path.
///
/// Receives the CLI's [`CrossAgentRequest`] (posted to
/// `POST /api/v1/sessions/{id}/messages`), snapshots a live [`Directory`],
/// resolves the recipient descriptor, runs [`evaluate_message_policy`] with the
/// **real** request chain (depth, fan-out, budget, trust boundary), then
/// dispatches:
///
/// * **Deliver → peer agent**: delivered into that session via the attributed
///   delivery seam. `--await` is not supported for peer-agent recipients in M3
///   (see [`dispatch_peer_agent`]) — the flag is surfaced, not silently dropped.
/// * **Deliver / hold → human**: routed through the DB-backed
///   [`BasicNotificationRouter`]; on `--await` the requester parks on
///   `publish_and_await` and resumes when the person's reply resolves it.
/// * **Under-granted / production hold**: recorded + reported (routed to the
///   Manager / approver) without silently reaching the recipient.
/// * **Reject**: the runaway-guard rejection is surfaced (403).
///
/// Authorization (the requester's granted categories) is resolved from
/// `principal` via [`AppState::grantee_resolver`] — never a request header.
pub async fn handle_cross_agent_request(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: Option<&Claims>,
    session_id: &str,
    headers: &HeaderMap,
    request: CrossAgentRequest,
) -> ServerResult<(StatusCode, Json<CrossAgentResponse>)> {
    // Validate the requesting session belongs to the tenant (and get its status
    // for the reply-return delivery + its workspace root for org resolution).
    let requester = require_tenant_session(state, tenant_ctx, session_id).await?;
    let project = requester.session.project_id.clone();
    let workspace_root_buf =
        std::path::PathBuf::from(requester.session.workspace.mount_path.clone());

    // 1. Snapshot the live directory + resolve the (already-parsed) recipient.
    let directory = snapshot_directory(
        state,
        tenant_ctx,
        session_id,
        &workspace_root_buf,
        &request.recipient,
    )
    .await;
    let resolved = directory.resolve(&request.recipient);
    if resolved.is_empty() {
        return Ok((
            StatusCode::OK,
            Json(CrossAgentResponse {
                correlation_id: request.correlation_id,
                resolved: Vec::new(),
                reply: None,
                note: "no reachable recipient resolved for the descriptor".to_string(),
                decision: "no_recipient".to_string(),
            }),
        ));
    }
    let resolved_summaries: Vec<String> = resolved.iter().map(|r| r.display_name.clone()).collect();

    // Dispatch to the primary (first) resolved recipient; the full resolved set
    // is returned for the requesting agent's confirmation.
    let recipient = &resolved[0];

    // 2. Authorization (mandate A): the requester's granted request categories come
    //    from the resolved principal + the session workspace's org context via
    //    `state.grantee_resolver` — NOT any request header. A client cannot
    //    self-certify a grant it does not hold.
    let (_role, authority) = state
        .grantee_resolver
        .resolve(
            principal,
            tenant_ctx,
            project.as_deref(),
            Some(&workspace_root_buf),
        )
        .await;
    let mut granted: Vec<String> =
        authority.grants.iter().map(|c| c.as_str().to_string()).collect();
    // A `"*"` wildcard authority holds every category; make the pure policy's
    // string match pass for the named category (and every known category).
    if authority.wildcard {
        for cat in RequestCategory::ALL {
            let s = cat.as_str().to_string();
            if !granted.iter().any(|g| g == &s) {
                granted.push(s);
            }
        }
        if let Some(cat) = &request.category {
            if !granted.iter().any(|g| g == cat) {
                granted.push(cat.clone());
            }
        }
    }

    // 3. Feed REAL runaway-guard values (bug-fix 1): the request's chain depth, the
    //    fan-out of THIS hop (how many recipients resolved), a budget that draws
    //    down with depth, and a trust boundary derived from whether the target is
    //    a task-DAG peer (same boundary) or an external capability/standing agent.
    let depth = request.hop_depth;
    let fanout = resolved.len() as u32;
    let budget_remaining = CROSS_AGENT_MESSAGE_BUDGET.saturating_sub(depth);
    let cross_trust_boundary = match &recipient.target {
        // A peer in the same task DAG shares the caller's trust boundary; an
        // agent resolved from outside the task (a capability/standing agent) is
        // across a boundary → delivered untrusted.
        ResolvedTarget::AgentSession {
            session_id: rid, ..
        } => !directory.task_peers.iter().any(|p| &p.session_id == rid),
        // Human recipients always take the approval gate; trust framing does not
        // apply to the (parked) request itself.
        ResolvedTarget::Human { .. } => false,
    };

    let policy = evaluate_message_policy(&MessagePolicyInput {
        category: request.category.clone(),
        granted_categories: granted,
        recipient_class: recipient.recipient_class(),
        advisory: request.advisory,
        budget_remaining,
        depth,
        max_depth: MAX_CHAIN_DEPTH,
        fanout,
        max_fanout: MAX_FANOUT,
        cross_trust_boundary,
    });

    let display = from_display(headers, principal, session_id);

    // 4. Dispatch by decision.
    match &policy {
        PolicyDecision::Reject { reason } => Err(ServerError::Forbidden(format!(
            "cross-agent message rejected: {reason:?}"
        ))),
        // Under-granted category: recorded + routed to the Manager, never silently
        // sent to the recipient.
        PolicyDecision::HoldForApproval {
            reason: HoldReason::UnderGranted,
            route,
        } => Ok((
            StatusCode::ACCEPTED,
            Json(CrossAgentResponse {
                correlation_id: request.correlation_id,
                resolved: resolved_summaries,
                reply: None,
                note: format!(
                    "held for approval (under-granted category {:?}); routed to {route:?}",
                    request.category
                ),
                decision: "hold".to_string(),
            }),
        )),
        PolicyDecision::Deliver { trust } => {
            let trust = *trust;
            match &recipient.target {
                ResolvedTarget::Human { .. } => {
                    dispatch_human(
                        state,
                        tenant_ctx,
                        session_id,
                        requester.session.status,
                        headers,
                        &display,
                        &request,
                        recipient,
                        resolved_summaries,
                    )
                    .await
                }
                ResolvedTarget::AgentSession {
                    session_id: recipient_session_id,
                    ..
                } => {
                    dispatch_peer_agent(
                        state,
                        tenant_ctx,
                        session_id,
                        &display,
                        &request,
                        recipient_session_id,
                        trust,
                        resolved_summaries,
                    )
                    .await
                }
            }
        }
        // Advisory / human / production hold. A human recipient IS contacted (the
        // person is the approver of their own message); a production-owning agent
        // hold is recorded without silently steering it.
        PolicyDecision::HoldForApproval { reason, route } => match &recipient.target {
            ResolvedTarget::Human { .. } => {
                dispatch_human(
                    state,
                    tenant_ctx,
                    session_id,
                    requester.session.status,
                    headers,
                    &display,
                    &request,
                    recipient,
                    resolved_summaries,
                )
                .await
            }
            ResolvedTarget::AgentSession { .. } => Ok((
                StatusCode::ACCEPTED,
                Json(CrossAgentResponse {
                    correlation_id: request.correlation_id,
                    resolved: resolved_summaries,
                    reply: None,
                    note: format!("held for approval ({reason:?}); routed to {route:?}"),
                    decision: "hold".to_string(),
                }),
            )),
        },
    }
}

/// Deliver a resolved cross-agent message into a peer agent session via the
/// attributed-delivery seam, framed `[from: <sender> (agent)]`.
///
/// **Bug-fix 2 (`--await` for peer agents):** awaiting a peer agent's reply
/// inline would need a park/resume registry keyed on the correlation id for agent
/// sessions, which M3 does not provide (only the human notification path parks).
/// Rather than silently drop `--await`, the flag is made **explicit**: the
/// message is delivered and the response note states the reply — if any — returns
/// asynchronously as a normal peer message, not inline. A test asserts this.
#[allow(clippy::too_many_arguments)]
async fn dispatch_peer_agent(
    state: &AppState,
    tenant_ctx: &TenantContext,
    from_session: &str,
    from_display: &str,
    request: &CrossAgentRequest,
    recipient_session_id: &str,
    trust: ParticipantTrust,
    resolved_summaries: Vec<String>,
) -> ServerResult<(StatusCode, Json<CrossAgentResponse>)> {
    let recipient = require_tenant_session(state, tenant_ctx, recipient_session_id).await?;
    let sender = peer_agent_sender(from_session, from_display, trust);
    deliver_to_session_as(
        state.session_store.clone(),
        state.task_controller.clone(),
        None,
        recipient_session_id,
        recipient.session.status,
        &request.body,
        SessionDeliverer::System,
        Some(sender),
    )
    .await?;

    let note = if request.await_reply {
        format!(
            "delivered to peer agent {recipient_session_id}; --await is not supported for \
             peer-agent recipients in M3 — the reply, if any, returns asynchronously as a peer \
             message rather than inline"
        )
    } else {
        format!("delivered to peer agent {recipient_session_id}")
    };

    Ok((
        StatusCode::OK,
        Json(CrossAgentResponse {
            correlation_id: request.correlation_id.clone(),
            resolved: resolved_summaries,
            reply: None,
            note,
            decision: "deliver".to_string(),
        }),
    ))
}

/// Route a resolved cross-agent message to a **human** recipient through the
/// DB-backed notification router, parking + resuming the requester on `--await`.
#[allow(clippy::too_many_arguments)]
async fn dispatch_human(
    state: &AppState,
    tenant_ctx: &TenantContext,
    from_session: &str,
    from_status: ah_rest_api_contract::SessionStatus,
    headers: &HeaderMap,
    from_display: &str,
    request: &CrossAgentRequest,
    recipient: &ResolvedRecipient,
    resolved_summaries: Vec<String>,
) -> ServerResult<(StatusCode, Json<CrossAgentResponse>)> {
    // Build the real Notification-Routing publish request targeting the person.
    let Some(mut notif) = human_message_request(
        from_session,
        from_display,
        recipient,
        &request.body,
        &request.correlation_id,
    ) else {
        return Err(ServerError::Internal(
            "resolved recipient is not a human".to_string(),
        ));
    };

    // The DB-backed router requires the persistent notification store + resolver.
    // OSS-graceful: without them, the person cannot be reached persistently.
    let (Some(store), Some(resolver)) = (
        state.notification_routes.clone(),
        state.notification_resolver.clone(),
    ) else {
        return Ok((
            StatusCode::ACCEPTED,
            Json(CrossAgentResponse {
                correlation_id: request.correlation_id.clone(),
                resolved: resolved_summaries,
                reply: None,
                note: "human recipient resolved but no notification store is wired \
                       (OSS default); message not routed"
                    .to_string(),
                decision: "deliver".to_string(),
            }),
        ));
    };

    let tenant_id = tenant_ctx.tenant_id().as_str().to_string();
    // Retarget the notification to the request's tenant (the bridge stamps the
    // OSS single-tenant default in the role recipient).
    if let NotificationRecipient::Role {
        tenant_id: role_tenant,
        ..
    } = &mut notif.recipient
    {
        *role_tenant = tenant_id.clone();
    }

    let router = BasicNotificationRouter::with_resolver_and_awaiters(
        store,
        state.notification_sinks.clone(),
        resolver,
        state.notification_awaiters.clone(),
        tenant_id,
    );

    if !request.await_reply {
        // Fire-and-forget: publish on the person's channel, do not park.
        match router.publish(notif).await {
            Ok(_) => Ok((
                StatusCode::ACCEPTED,
                Json(CrossAgentResponse {
                    correlation_id: request.correlation_id.clone(),
                    resolved: resolved_summaries,
                    reply: None,
                    note: format!(
                        "routed to {} via Notification Routing",
                        recipient.display_name
                    ),
                    decision: "deliver".to_string(),
                }),
            )),
            Err(err) => Err(ServerError::Internal(format!(
                "failed to route cross-agent message to human: {err}"
            ))),
        }
    } else {
        // `--await`: bound the wait, then PARK on publish_and_await. The person's
        // reply (resolving the awaiter) RESUMES us; the reply becomes the answer.
        notif.expect_response = true;
        notif.expires_at = Some(chrono::Utc::now() + chrono::Duration::seconds(DEFAULT_AWAIT_SECS));
        let autonomy = autonomy_from_headers(headers);

        match router.publish_and_await(notif).await {
            Ok(resolved) => {
                let reply_body = response_text(&resolved.response);
                // Resume the parked requester: deliver the reply back into the
                // requesting session as an attributed ChannelParticipant.
                let reply_participant = human_reply_participant(recipient, &reply_body);
                deliver_to_session_as(
                    state.session_store.clone(),
                    state.task_controller.clone(),
                    None,
                    from_session,
                    from_status,
                    &reply_body,
                    SessionDeliverer::System,
                    Some(reply_participant),
                )
                .await?;
                Ok((
                    StatusCode::OK,
                    Json(CrossAgentResponse {
                        correlation_id: request.correlation_id.clone(),
                        resolved: resolved_summaries,
                        reply: Some(reply_body),
                        note: format!("{} replied", recipient.display_name),
                        decision: "deliver".to_string(),
                    }),
                ))
            }
            Err(RouterError::Timeout(_)) => {
                // No reply within the window: run the autonomy fallback rather
                // than hanging the session.
                let fallback = resolve_await_timeout(autonomy);
                Ok((
                    StatusCode::ACCEPTED,
                    Json(CrossAgentResponse {
                        correlation_id: request.correlation_id.clone(),
                        resolved: resolved_summaries,
                        reply: None,
                        note: format!(
                            "no reply within {DEFAULT_AWAIT_SECS}s; autonomy fallback: {fallback:?}"
                        ),
                        decision: "deliver".to_string(),
                    }),
                ))
            }
            Err(err) => Err(ServerError::Internal(format!(
                "failed to await human reply: {err}"
            ))),
        }
    }
}
