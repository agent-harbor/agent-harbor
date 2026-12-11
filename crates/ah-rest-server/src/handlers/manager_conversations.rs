// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/manager/conversations`: the Manager conversation registry
//! (`specs/REST-Service/API.md` § Manager Conversations;
//! `specs/Manager-Agent.md` `FM-AREQ45`..`FM-AREQ48`).
//!
//! The registry is [`crate::manager_conversations::ConversationStore`]. A
//! conversation's badge (`waiting.proposedAreqs`) and the refusal to settle
//! one with a proposal still waiting are read from the AREQ ledger, so the
//! two can never disagree.

use std::collections::HashMap;

use ah_rest_api_contract::areq_ledger::{
    AreqStage, Conversation, ConversationLineage, ConversationListResponse, ConversationOrigin,
    ConversationState, ConversationSummary, ConversationTurn, ConversationTurnsResponse,
    CreateConversationRequest, LineageRole, MarkConversationReadRequest, PostTurnRequest,
    RenameConversationRequest, SettleConversationRequest, TurnAuthor,
};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{KeepAlive, Sse};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use ah_local_db::TenantContext;
use ah_rest_api_contract::FeedbackListResponse;

use crate::data_auth::DataPrincipal;
use crate::error::{ServerError, ServerResult};
use crate::manager_conversation_stream::Cursor;
use crate::manager_conversations::ListFilter;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// Who is calling a conversation route. An agent session is known only by
/// its capability token ([`DataPrincipal::AgentSession`]), never by what the
/// body claims: the author of a turn and whether a conversation is the
/// Manager's are derived here (agent-upgrades P3, 2026-11-18).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Caller {
    /// No agent credential: the operator (the WebUI, or `ah` outside a session).
    Operator,
    /// A session of the workspace's Manager (its execution contract's launch
    /// caller is the Manager).
    Manager { session_id: String },
}

/// The tenant of the request: the caller's organization, or the default
/// tenant when the server is single-user and no tenant context is attached.
fn tenant_of(tenant: Option<Extension<TenantContext>>) -> String {
    tenant
        .map(|Extension(ctx)| ctx.org_id().as_str().to_string())
        .unwrap_or_else(|| TenantContext::default().org_id().as_str().to_string())
}

async fn caller(state: &AppState, principal: Option<&DataPrincipal>) -> ServerResult<Caller> {
    let Some(DataPrincipal::AgentSession { session_id, .. }) = principal else {
        return Ok(Caller::Operator);
    };
    // The same check the route layer makes before it admits the token
    // (`data_auth::manager_session`): the session's execution contract names
    // the Manager as its launch caller. Its labels prove nothing.
    if crate::data_auth::manager_session(state, session_id).await?.is_some() {
        Ok(Caller::Manager {
            session_id: session_id.clone(),
        })
    } else {
        Err(ServerError::Forbidden(format!(
            "session {session_id} is not a session of the workspace's Manager; only the Manager \
             and the operator take part in Manager conversations"
        )))
    }
}

/// The proposed AREQs of each conversation, by conversation id.
async fn proposals_by_conversation(state: &AppState) -> HashMap<String, Vec<String>> {
    let mut by_conversation: HashMap<String, Vec<String>> = HashMap::new();
    // A ledger that cannot be computed shows no badge rather than failing
    // the conversation list; the ledger's own endpoint reports why.
    if let Ok(ledger) = state.config.areq_ledger.current().await {
        for entry in ledger.items.iter().filter(|e| e.stage == AreqStage::Proposed) {
            if let Some(conversation) = &entry.conversation_id {
                by_conversation.entry(conversation.clone()).or_default().push(entry.key.clone());
            }
        }
    }
    by_conversation
}

fn waiting_count(waiting: &HashMap<String, Vec<String>>) -> impl Fn(&str) -> u64 + '_ {
    |id| waiting.get(id).map_or(0, |keys| keys.len() as u64)
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub state: Option<String>,
}

/// `GET /api/v1/manager/conversations`
pub async fn list_conversations(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Query(query): Query<ListQuery>,
) -> ServerResult<Json<ConversationListResponse>> {
    let filter = match query.state.as_deref() {
        None | Some("") => ListFilter::Visible,
        Some("all") => ListFilter::All,
        Some("active") => ListFilter::Only(ConversationState::Active),
        Some("settled") => ListFilter::Only(ConversationState::Settled),
        Some("hidden") => ListFilter::Only(ConversationState::Hidden),
        Some(other) => {
            return Err(ServerError::BadRequest(format!(
                "`state` is active, settled, hidden or all, not `{other}`"
            )));
        }
    };
    let waiting = proposals_by_conversation(&state).await;
    let count = waiting_count(&waiting);
    let tenant = tenant_of(tenant);
    let store = &state.config.manager_conversations;
    Ok(Json(ConversationListResponse {
        items: store.list(Some(&tenant), filter, &count, Utc::now()),
        hide_settled_after_secs: store.hide_settled_after().as_secs(),
    }))
}

/// The owner who talks to a tenant's Manager first is its installer: the
/// identity its credential carries (FM23). Recorded before the Manager's
/// session is launched. The credential is minted with the owner role, so only
/// a caller whose authoritative role is `owner` can become the installer: a
/// plain member who posts a turn is not recorded, and a tenant with no owner
/// installer gets no Manager credential (fail closed).
fn record_installer(state: &AppState, tenant: &str, acting: Option<&AuthenticatedTenantPrincipal>) {
    let Some(principal) = acting.filter(|principal| principal.role.as_deref() == Some("owner"))
    else {
        return;
    };
    if let Some(user) = principal.user_id.as_deref() {
        state.config.manager_tenants.record_installer(tenant, user);
    }
}

/// `POST /api/v1/manager/conversations`. From the operator by default; with
/// an `event`, `schedule` or `split` origin it is the Manager starting one
/// (`ah agent conversation start`), and its message is a Manager turn.
pub async fn create_conversation(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    principal: Option<Extension<DataPrincipal>>,
    acting: Option<Extension<AuthenticatedTenantPrincipal>>,
    Json(mut request): Json<CreateConversationRequest>,
) -> ServerResult<(StatusCode, Json<Conversation>)> {
    let who = caller(&state, principal.as_deref()).await?;
    let author = match &who {
        Caller::Operator => {
            if request.origin.is_some_and(|o| o != ConversationOrigin::Operator) {
                return Err(ServerError::Forbidden(
                    "only the Manager starts a conversation on an event, a schedule or a split"
                        .into(),
                ));
            }
            TurnAuthor::Operator
        }
        Caller::Manager { .. } => {
            // The Manager never starts one as the operator; `event` is its default.
            if request.origin.is_none_or(|o| o == ConversationOrigin::Operator) {
                request.origin = Some(ConversationOrigin::Event);
            }
            TurnAuthor::Manager
        }
    };
    let tenant = tenant_of(tenant);
    let conversation =
        state
            .config
            .manager_conversations
            .create(&tenant, request, author, Utc::now())?;
    // A conversation the Manager opens is served, for its opening turn, by the
    // session that opened it: the stream's first routing decision.
    if let Caller::Manager { session_id } = who {
        state.config.manager_conversations.record_lineage(
            Some(&tenant),
            &conversation.summary.id,
            ConversationLineage {
                session_id,
                role: LineageRole::Reply,
                for_turn: 1,
                reused: false,
                at: Utc::now(),
            },
        )?;
    }
    // The operator's first message is answered by a Manager fork (FM-AREQ47);
    // a conversation the Manager started waits for the operator.
    if author == TurnAuthor::Operator {
        record_installer(&state, &tenant, acting.as_deref());
        crate::manager_conversation_reply::spawn_reply(
            state.clone(),
            tenant,
            conversation.summary.id.clone(),
        );
    }
    Ok((StatusCode::CREATED, Json(conversation)))
}

/// The sessions that served a conversation: its turns' event forks, in turn
/// order, each once.
fn fork_sessions(conversation: &Conversation) -> Vec<String> {
    let mut forks: Vec<String> = Vec::new();
    for fork in conversation.turns.iter().filter_map(|t| t.fork_session_id.as_ref()) {
        if !forks.contains(fork) {
            forks.push(fork.clone());
        }
    }
    forks
}

/// `GET /api/v1/manager/conversations/{id}`
pub async fn get_conversation(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Path(id): Path<String>,
) -> ServerResult<Json<Conversation>> {
    let waiting = proposals_by_conversation(&state).await;
    let count = waiting_count(&waiting);
    let mut conversation = state.config.manager_conversations.get(
        Some(&tenant_of(tenant.clone())),
        &id,
        &count,
        Utc::now(),
    )?;
    // The badge counts the forks' open questions (FB-8); an unreadable
    // feedback table leaves it at 0 rather than failing the conversation.
    if let Some(Extension(tenant_ctx)) = tenant {
        let forks = fork_sessions(&conversation);
        if !forks.is_empty() {
            match crate::handlers::feedback::feedback_of_sessions(
                &state,
                &tenant_ctx,
                &forks,
                Some("pending"),
            )
            .await
            {
                Ok(open) => conversation.summary.waiting.feedback_requests = open.len() as u64,
                Err(error) => {
                    tracing::warn!(%error, conversation = %id, "count the forks' questions")
                }
            }
        }
    }
    Ok(Json(conversation))
}

#[derive(Debug, Deserialize)]
pub struct ConversationFeedbackQuery {
    pub status: Option<String>,
}

/// `GET /api/v1/manager/conversations/{id}/feedback?status=pending`: the
/// conversation's questions, the feedback requests its forks raised (FB-8,
/// HOME-21). Each item keeps its own `taskId`; it is answered through
/// `POST /tasks/{taskId}/feedback/{fid}/respond`.
pub async fn list_conversation_feedback(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Path(id): Path<String>,
    Query(query): Query<ConversationFeedbackQuery>,
) -> ServerResult<Json<FeedbackListResponse>> {
    let conversation = state.config.manager_conversations.get(
        Some(tenant_ctx.org_id().as_str()),
        &id,
        &|_| 0,
        Utc::now(),
    )?;
    let forks = fork_sessions(&conversation);
    let items = crate::handlers::feedback::feedback_of_sessions(
        &state,
        &tenant_ctx,
        &forks,
        query.status.as_deref(),
    )
    .await?;
    Ok(Json(FeedbackListResponse {
        task_id: String::new(),
        total: items.len() as i64,
        items,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnsQuery {
    pub last: Option<usize>,
    pub since: Option<DateTime<Utc>>,
    pub after_seq: Option<u64>,
}

/// `GET /api/v1/manager/conversations/{id}/turns`
pub async fn list_turns(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Path(id): Path<String>,
    Query(query): Query<TurnsQuery>,
) -> ServerResult<Json<ConversationTurnsResponse>> {
    let items = state.config.manager_conversations.turns(
        Some(&tenant_of(tenant)),
        &id,
        query.last,
        query.since,
        query.after_seq,
    )?;
    Ok(Json(ConversationTurnsResponse { items }))
}

/// `GET /api/v1/manager/conversations/{id}/events`: the conversation's fused
/// stream (`crate::manager_conversation_stream`), from the `from` query or the
/// `Last-Event-ID` header on, following it live.
pub async fn stream_conversation_events(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> ServerResult<Sse<crate::handlers::sessions::SessionSseStream>> {
    let tenant = tenant_of(tenant);
    // Another tenant's conversation is a 404 before anything else is said.
    if !state.config.manager_conversations.exists(Some(&tenant), &id) {
        return Err(ServerError::NotFound(format!("no conversation `{id}`")));
    }
    let cursor = Cursor::from_request(
        query.get("from").map(String::as_str),
        headers.get("last-event-id").and_then(|value| value.to_str().ok()),
    )
    .map_err(ServerError::BadRequest)?;
    let frames = crate::manager_conversation_stream::follow(state, tenant, id, cursor);
    Ok(Sse::new(frames).keep_alive(
        KeepAlive::new().interval(std::time::Duration::from_secs(15)).text("keep-alive"),
    ))
}

/// `POST /api/v1/manager/conversations/{id}/turns`
pub async fn post_turn(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    principal: Option<Extension<DataPrincipal>>,
    acting: Option<Extension<AuthenticatedTenantPrincipal>>,
    Path(id): Path<String>,
    Json(request): Json<PostTurnRequest>,
) -> ServerResult<(StatusCode, Json<ConversationTurn>)> {
    let tenant = tenant_of(tenant);
    // Another tenant's conversation is a 404 before anything else is said.
    if !state.config.manager_conversations.exists(Some(&tenant), &id) {
        return Err(ServerError::NotFound(format!("no conversation `{id}`")));
    }
    // The body's `author` may only confirm what the credential says.
    let (author, fork_session_id) = match caller(&state, principal.as_deref()).await? {
        Caller::Operator => match request.author {
            None | Some(TurnAuthor::Operator) => (TurnAuthor::Operator, None),
            Some(_) => {
                return Err(ServerError::Forbidden(
                    "a Manager turn is posted by a Manager session with its own credential".into(),
                ));
            }
        },
        Caller::Manager { session_id } => match request.author {
            None | Some(TurnAuthor::Manager) => (TurnAuthor::Manager, Some(session_id)),
            Some(_) => {
                return Err(ServerError::Forbidden(
                    "a Manager session posts only Manager turns".into(),
                ));
            }
        },
    };
    let turn = state.config.manager_conversations.post_turn(
        Some(&tenant),
        &id,
        author,
        &request.text,
        fork_session_id,
        Utc::now(),
    )?;
    // An operator's turn is answered by a Manager fork, in the background:
    // the reply arrives as a later `manager` turn (FM-AREQ47).
    if author == TurnAuthor::Operator {
        record_installer(&state, &tenant, acting.as_deref());
        crate::manager_conversation_reply::spawn_reply(state.clone(), tenant, id.clone());
    }
    Ok((StatusCode::CREATED, Json(turn)))
}

async fn summary_of(
    state: &AppState,
    tenant: &str,
    id: &str,
) -> ServerResult<Json<ConversationSummary>> {
    let waiting = proposals_by_conversation(state).await;
    let count = waiting_count(&waiting);
    Ok(Json(
        state
            .config
            .manager_conversations
            .get(Some(tenant), id, &count, Utc::now())?
            .summary,
    ))
}

/// `POST /api/v1/manager/conversations/{id}/settle`: refused (`409`) while a
/// proposed AREQ of the conversation waits on the operator.
pub async fn settle_conversation(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Path(id): Path<String>,
    body: Bytes,
) -> ServerResult<Json<ConversationSummary>> {
    let tenant = tenant_of(tenant);
    let request: SettleConversationRequest = optional_body(&body)?;
    let waiting = proposals_by_conversation(&state).await;
    let blocking = waiting.get(&id).cloned().unwrap_or_default();
    state.config.manager_conversations.settle(
        Some(&tenant),
        &id,
        request.note,
        &blocking,
        Utc::now(),
    )?;
    summary_of(&state, &tenant, &id).await
}

/// `POST /api/v1/manager/conversations/{id}/reopen`
pub async fn reopen_conversation(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Path(id): Path<String>,
) -> ServerResult<Json<ConversationSummary>> {
    let tenant = tenant_of(tenant);
    state.config.manager_conversations.reopen(Some(&tenant), &id)?;
    summary_of(&state, &tenant, &id).await
}

/// `POST /api/v1/manager/conversations/{id}/read`
pub async fn mark_read(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Path(id): Path<String>,
    body: Bytes,
) -> ServerResult<StatusCode> {
    let request: MarkConversationReadRequest = optional_body(&body)?;
    state
        .config
        .manager_conversations
        .mark_read(Some(&tenant_of(tenant)), &id, request.seq)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PATCH /api/v1/manager/conversations/{id}`
pub async fn rename_conversation(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    Path(id): Path<String>,
    Json(request): Json<RenameConversationRequest>,
) -> ServerResult<Json<ConversationSummary>> {
    let tenant = tenant_of(tenant);
    state.config.manager_conversations.rename(Some(&tenant), &id, &request.title)?;
    summary_of(&state, &tenant, &id).await
}

fn optional_body<T: serde::de::DeserializeOwned + Default>(body: &Bytes) -> ServerResult<T> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body)
        .map_err(|e| ServerError::BadRequest(format!("invalid JSON body: {e}")))
}
