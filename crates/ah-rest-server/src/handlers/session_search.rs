// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session search over the server's session index
//! (`specs/Fleet-Session-Archive.md` §4; `specs/Federated-Session-Search.md`
//! §3.3 and §5; milestone FSA5).
//!
//! - `GET /api/v1/search/sessions?q=&limit=&agent=&stream=`: the sessions of
//!   the caller's tenant whose recording matches `q`, ranked
//!   (`ah_local_db::chat_history::session_index`, "Ranking"), as the
//!   `agent_harbor` hits of the §5 schema. An imported session's hit carries
//!   `imported: true` and its origin. With `stream=true` the hits arrive as
//!   the §3.1 stream: Server-Sent Events when the client accepts
//!   `text/event-stream`, newline-delimited JSON otherwise.
//! - `GET /api/v1/sessions/{id}/excerpt?around=&context=&max=`: the turns of
//!   one session around the turns that match `around` (`ah session show
//!   --around`). It is a session route, so the session team scope applies.
//!
//! Both first index the tenant's sessions whose entry is missing or older
//! than their recording (`crate::session_index::catch_up`), so what was
//! recorded is what is found. Every query runs in the tenant's signed
//! transaction and names the tenant; a hit is returned only for a session the
//! caller may address (its tenant and, on a team-scoped server, its team), so
//! no tenant finds another tenant's sessions.
//!
//! Executors are not asked yet: the federated fan-out of §3.3 item 2 is
//! planned, and a streamed search reports the server as its only node.

use std::collections::HashSet;
use std::time::Instant;

use ah_local_db::{
    EncryptedChatHistoryStore, IndexedTurnKind, MatchTier, SessionIndexHit, SessionIndexQuery,
    TeamContext, TenantContext,
};
use ah_rest_api_contract::{
    AgentHarborSessionHit, SESSION_SEARCH_DEFAULT_LIMIT, SESSION_SEARCH_LOCAL_NODE,
    SESSION_SEARCH_MAX_LIMIT, SessionExcerptResponse, SessionSearchDone, SessionSearchHit,
    SessionSearchProgress, SessionSearchResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::error::{ServerError, ServerResult};
use crate::session_index::{self, CATCH_UP_BUDGET, indexes_rowless_recordings};
use crate::state::AppState;

/// The longest query accepted.
const MAX_QUERY_CHARS: usize = 4096;

/// The most excerpt windows one request returns, and the most turns of
/// context on each side of a match.
const MAX_EXCERPT_WINDOWS: usize = 20;
const MAX_EXCERPT_CONTEXT: usize = 10;

/// Query of `GET /api/v1/search/sessions`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionSearchParams {
    /// The query (`query` is accepted as well).
    pub q: Option<String>,
    pub query: Option<String>,
    /// Hits to return, 1 to 100 (default 20).
    pub limit: Option<usize>,
    /// Only sessions of this agent (`claude-code`, `codex`, …).
    pub agent: Option<String>,
    /// Stream the hits (`specs/Federated-Session-Search.md` §3.1).
    pub stream: Option<bool>,
}

/// Query of `GET /api/v1/sessions/{id}/excerpt`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionExcerptParams {
    /// The text to find.
    pub around: Option<String>,
    /// Turns on each side of a match (default 2, at most 10).
    pub context: Option<usize>,
    /// Matches to show (default 3, at most 20).
    pub max: Option<usize>,
}

fn validated_query(raw: Option<&str>, name: &str) -> ServerResult<String> {
    let query = raw.map(str::trim).unwrap_or_default();
    if query.is_empty() {
        return Err(ServerError::BadRequest(format!("`{name}` is required")));
    }
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(ServerError::BadRequest(format!(
            "`{name}` is longer than {MAX_QUERY_CHARS} characters"
        )));
    }
    Ok(query.to_string())
}

/// `GET /api/v1/search/sessions`.
pub async fn search_sessions(
    Extension(tenant): Extension<TenantContext>,
    Extension(team): Extension<TeamContext>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<SessionSearchParams>,
) -> ServerResult<Response> {
    let started = Instant::now();
    let query = validated_query(params.q.as_deref().or(params.query.as_deref()), "q")?;
    let limit = params
        .limit
        .unwrap_or(SESSION_SEARCH_DEFAULT_LIMIT)
        .clamp(1, SESSION_SEARCH_MAX_LIMIT);
    let org_id = tenant.org_id().as_str().to_string();
    let store = session_index::index_store(&state).await?;
    session_index::catch_up(&state, &org_id, CATCH_UP_BUDGET).await?;

    // Ask for more than `limit`: hits the caller may not address are dropped
    // after ranking.
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    let found = store
        .search_session_index(
            tx.as_mut(),
            &org_id,
            &SessionIndexQuery {
                query: query.clone(),
                agent: params.agent.clone().filter(|a| !a.trim().is_empty()),
                limit: limit.saturating_mul(4).max(limit + 16),
            },
        )
        .await
        .map_err(crate::handlers::chat_history::map_chat_history_err)?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;

    let addressable = addressable_sessions(&state, &team, &org_id, &found.hits).await?;
    let hits: Vec<SessionSearchHit> = found
        .hits
        .into_iter()
        .filter(|hit| addressable.contains(&hit.session_id))
        .take(limit)
        .map(hit_of)
        .collect();
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if params.stream.unwrap_or(false) {
        return Ok(stream_response(
            &headers,
            &hits,
            found.truncated,
            elapsed_ms,
        ));
    }
    Ok(Json(SessionSearchResponse {
        query,
        total_hits: hits.len(),
        hits,
        truncated: found.truncated,
        elapsed_ms,
    })
    .into_response())
}

/// The hit ids the caller may address: sessions of its tenant (and team,
/// where teams scope sessions), and on a single-user server also the
/// recordings it holds without a session row.
async fn addressable_sessions(
    state: &AppState,
    team: &TeamContext,
    org_id: &str,
    hits: &[SessionIndexHit],
) -> ServerResult<HashSet<String>> {
    let ids: Vec<String> = hits.iter().map(|hit| hit.session_id.clone()).collect();
    let allow_unscoped = indexes_rowless_recordings(state);
    let mut visible = state
        .session_store
        .existing_session_ids_for_team(
            &ids,
            org_id,
            team.team().map(|team| team.as_str()),
            allow_unscoped,
        )
        .await
        .map_err(|error| ServerError::Internal(format!("resolving session scope: {error}")))?;
    if allow_unscoped {
        for id in &ids {
            if visible.contains(id) {
                continue;
            }
            let has_row = state
                .session_store
                .get_session(id)
                .await
                .map_err(|error| ServerError::Internal(format!("looking up a session: {error}")))?
                .is_some();
            if !has_row {
                visible.insert(id.clone());
            }
        }
    }
    Ok(visible)
}

/// The §5 `agent_harbor` hit of one ranked session.
fn hit_of(hit: SessionIndexHit) -> SessionSearchHit {
    let metadata = hit.metadata;
    let imported = metadata.imported;
    SessionSearchHit::AgentHarbor(Box::new(AgentHarborSessionHit {
        session_id: hit.session_id,
        task_id: None,
        title: metadata.title,
        origin_node: metadata
            .origin_node
            .clone()
            .unwrap_or_else(|| SESSION_SEARCH_LOCAL_NODE.to_string()),
        origin_server: None,
        agent_type: metadata.agent,
        created_at: session_index::parse_time(&metadata.created_at),
        updated_at: session_index::parse_time(&metadata.updated_at),
        matched_snippet: hit.snippet,
        score: hit.score,
        has_filesystem_snapshots: !imported,
        imported,
        native_session_id: metadata.native_session_id.filter(|_| imported),
        native_file_path: metadata.native_path.filter(|_| imported),
        node_hostname: metadata.origin_host.filter(|_| imported),
        working_directory: metadata.working_directory,
        matched_in: hit.matched_kind.map(kind_name),
        pull_requests: metadata.pull_requests,
    }))
}

/// The wire name of a turn kind (its serde name).
fn kind_name(kind: IndexedTurnKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn tier_name(tier: MatchTier) -> String {
    serde_json::to_value(tier)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// A streamed search (`specs/Federated-Session-Search.md` §3.1): every hit,
/// the server's own progress, and the end.
fn stream_response(
    headers: &HeaderMap,
    hits: &[SessionSearchHit],
    truncated: bool,
    elapsed_ms: u64,
) -> Response {
    let sse = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|accept| accept.contains("text/event-stream"));
    let progress = SessionSearchProgress {
        node: SESSION_SEARCH_LOCAL_NODE.to_string(),
        status: "completed".to_string(),
        duration_ms: elapsed_ms,
    };
    let done = SessionSearchDone {
        total_hits: hits.len(),
        completed_nodes: 1,
        timed_out_nodes: 0,
        elapsed_ms,
        truncated,
    };
    let mut body = String::new();
    let mut emit = |event: &str, data: String| {
        if sse {
            body.push_str(&format!("event: {event}\ndata: {data}\n\n"));
        } else {
            body.push_str(&format!("{{\"event\":\"{event}\",\"data\":{data}}}\n"));
        }
    };
    for hit in hits {
        emit("hit", to_json(hit));
    }
    emit("progress", to_json(&progress));
    emit("done", to_json(&done));
    let content_type = if sse {
        "text/event-stream"
    } else {
        "application/x-ndjson"
    };
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

fn to_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

/// `GET /api/v1/sessions/{id}/excerpt`.
pub async fn session_excerpt(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(params): Query<SessionExcerptParams>,
) -> ServerResult<Json<SessionExcerptResponse>> {
    let query = validated_query(params.around.as_deref(), "around")?;
    let context = params.context.unwrap_or(2).min(MAX_EXCERPT_CONTEXT);
    let max = params.max.unwrap_or(3).clamp(1, MAX_EXCERPT_WINDOWS);
    let org_id = tenant.org_id().as_str().to_string();
    let allow_unscoped = indexes_rowless_recordings(&state);
    let has_row = state
        .session_store
        .get_session_for_tenant(&session_id, &org_id, allow_unscoped)
        .await
        .map_err(|error| ServerError::Internal(format!("looking up the session: {error}")))?
        .is_some();
    let has_recording = state
        .config
        .recordings_dir
        .as_ref()
        .is_some_and(|dir| crate::ahr_events::events_ahr_path(dir, &session_id).exists());
    if !(has_row || (allow_unscoped && has_recording)) {
        return Err(ServerError::SessionNotFound(session_id));
    }
    let store = session_index::index_store(&state).await?;
    session_index::refresh_session(&state, &store, &org_id, &session_id, has_row).await?;
    let excerpt = excerpt_of(&state, &store, &org_id, &session_id, &query, context, max)
        .await?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.clone()))?;
    Ok(Json(excerpt))
}

async fn excerpt_of(
    state: &AppState,
    store: &EncryptedChatHistoryStore,
    org_id: &str,
    session_id: &str,
    query: &str,
    context: usize,
    max: usize,
) -> ServerResult<Option<SessionExcerptResponse>> {
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let excerpt = store
        .session_index_excerpt(tx.as_mut(), org_id, session_id, query, context, max)
        .await
        .map_err(crate::handlers::chat_history::map_chat_history_err)?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(excerpt.map(|excerpt| SessionExcerptResponse {
        session_id: session_id.to_string(),
        query: query.to_string(),
        title: excerpt.metadata.title,
        agent_type: excerpt.metadata.agent,
        total_matches: excerpt.total_matches,
        windows: excerpt
            .windows
            .into_iter()
            .map(|window| ah_rest_api_contract::SessionExcerptWindow {
                matched_turn_index: window.matched_turn_index,
                tier: tier_name(window.tier),
                phrase: window.phrase,
                turns: window
                    .turns
                    .into_iter()
                    .map(|turn| ah_rest_api_contract::SessionExcerptTurn {
                        turn_index: turn.turn_index,
                        kind: kind_name(turn.kind),
                        created_at: turn.created_at,
                        text: turn.text,
                        matched: turn.matched,
                    })
                    .collect(),
            })
            .collect(),
    }))
}
