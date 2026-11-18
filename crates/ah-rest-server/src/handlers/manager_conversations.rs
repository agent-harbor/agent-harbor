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
    AreqStage, Conversation, ConversationListResponse, ConversationOrigin, ConversationState,
    ConversationSummary, ConversationTurn, ConversationTurnsResponse, CreateConversationRequest,
    MarkConversationReadRequest, PostTurnRequest, RenameConversationRequest,
    SettleConversationRequest, TurnAuthor,
};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::error::{ServerError, ServerResult};
use crate::manager_conversations::ListFilter;
use crate::state::AppState;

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
    let store = &state.config.manager_conversations;
    Ok(Json(ConversationListResponse {
        items: store.list(filter, &count, Utc::now()),
        hide_settled_after_secs: store.hide_settled_after().as_secs(),
    }))
}

/// `POST /api/v1/manager/conversations`. From the operator by default; with
/// an `event`, `schedule` or `split` origin it is the Manager starting one
/// (`ah agent conversation start`), and its message is a Manager turn.
pub async fn create_conversation(
    State(state): State<AppState>,
    Json(request): Json<CreateConversationRequest>,
) -> ServerResult<(StatusCode, Json<Conversation>)> {
    let author = match request.origin.unwrap_or(ConversationOrigin::Operator) {
        ConversationOrigin::Operator => TurnAuthor::Operator,
        _ => TurnAuthor::Manager,
    };
    let conversation = state.config.manager_conversations.create(request, author, Utc::now())?;
    // The operator's first message is answered by a Manager fork (FM-AREQ47);
    // a conversation the Manager started waits for the operator.
    if author == TurnAuthor::Operator {
        crate::manager_conversation_reply::spawn_reply(
            state.clone(),
            conversation.summary.id.clone(),
        );
    }
    Ok((StatusCode::CREATED, Json(conversation)))
}

/// `GET /api/v1/manager/conversations/{id}`
pub async fn get_conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<Conversation>> {
    let waiting = proposals_by_conversation(&state).await;
    let count = waiting_count(&waiting);
    Ok(Json(state.config.manager_conversations.get(
        &id,
        &count,
        Utc::now(),
    )?))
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
    Path(id): Path<String>,
    Query(query): Query<TurnsQuery>,
) -> ServerResult<Json<ConversationTurnsResponse>> {
    let items =
        state
            .config
            .manager_conversations
            .turns(&id, query.last, query.since, query.after_seq)?;
    Ok(Json(ConversationTurnsResponse { items }))
}

/// `POST /api/v1/manager/conversations/{id}/turns`
pub async fn post_turn(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<PostTurnRequest>,
) -> ServerResult<(StatusCode, Json<ConversationTurn>)> {
    let author = request.author.unwrap_or(TurnAuthor::Operator);
    if author == TurnAuthor::System {
        return Err(ServerError::BadRequest(
            "`system` turns are the server's own".into(),
        ));
    }
    let turn = state.config.manager_conversations.post_turn(
        &id,
        author,
        &request.text,
        request.fork_session_id,
        Utc::now(),
    )?;
    // An operator's turn is answered by a Manager fork, in the background:
    // the reply arrives as a later `manager` turn (FM-AREQ47).
    if author == TurnAuthor::Operator {
        crate::manager_conversation_reply::spawn_reply(state.clone(), id.clone());
    }
    Ok((StatusCode::CREATED, Json(turn)))
}

async fn summary_of(state: &AppState, id: &str) -> ServerResult<Json<ConversationSummary>> {
    let waiting = proposals_by_conversation(state).await;
    let count = waiting_count(&waiting);
    Ok(Json(
        state.config.manager_conversations.get(id, &count, Utc::now())?.summary,
    ))
}

/// `POST /api/v1/manager/conversations/{id}/settle`: refused (`409`) while a
/// proposed AREQ of the conversation waits on the operator.
pub async fn settle_conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ServerResult<Json<ConversationSummary>> {
    let request: SettleConversationRequest = optional_body(&body)?;
    let waiting = proposals_by_conversation(&state).await;
    let blocking = waiting.get(&id).cloned().unwrap_or_default();
    state
        .config
        .manager_conversations
        .settle(&id, request.note, &blocking, Utc::now())?;
    summary_of(&state, &id).await
}

/// `POST /api/v1/manager/conversations/{id}/reopen`
pub async fn reopen_conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<ConversationSummary>> {
    state.config.manager_conversations.reopen(&id)?;
    summary_of(&state, &id).await
}

/// `POST /api/v1/manager/conversations/{id}/read`
pub async fn mark_read(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ServerResult<StatusCode> {
    let request: MarkConversationReadRequest = optional_body(&body)?;
    state.config.manager_conversations.mark_read(&id, request.seq)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PATCH /api/v1/manager/conversations/{id}`
pub async fn rename_conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<RenameConversationRequest>,
) -> ServerResult<Json<ConversationSummary>> {
    state.config.manager_conversations.rename(&id, &request.title)?;
    summary_of(&state, &id).await
}

fn optional_body<T: serde::de::DeserializeOwned + Default>(body: &Bytes) -> ServerResult<T> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body)
        .map_err(|e| ServerError::BadRequest(format!("invalid JSON body: {e}")))
}
