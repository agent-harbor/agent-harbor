// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session search over the server's session index
//! (`specs/Fleet-Session-Archive.md` §4; `specs/Federated-Session-Search.md`
//! §3.3 and §5; milestone FSA5).
//!
//! - `GET /api/v1/search/sessions?q=&limit=&agent=&stream=`: the sessions of
//!   the caller's tenant whose recording matches `q`, ranked
//!   (`ah_local_db::chat_history::session_index`, "Ranking"), as the
//!   `agent_harbor` hits of the §5 schema. A hit carries the session's
//!   provenance where it has one (an imported session's origin host, native
//!   id and path), and `has_filesystem_snapshots` from the session's own
//!   snapshot state (`ah_local_db::SessionStore::ids_with_filesystem_snapshots`),
//!   never from how the session was created. With `stream=true` the hits
//!   arrive as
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
//! Both routes are data endpoints of the `session-history` source
//! (`crate::data_auth::data_endpoint_sources`,
//! `specs/Sensitive-Data-Sources.md` § "Daemon authentication as implemented
//! (SDS5)"), and every read is charged to the principal's read budget, masked
//! and audited here (`crate::data_access`, SDS6), as the chat-history reads
//! are. On a single-user server the data-auth layer admits only a session
//! capability token that lists the source, a UI credential or a validated
//! REST credential. A multi-tenant server keeps its tenant authentication and
//! scoping; its REST caller is charged per (organization, user), always
//! masked (it has no step-up), and audited in its organization's chain
//! (Fleet-Session-Archive FSA11; SDS § "Read budgets on a multi-tenant
//! server").
//!
//! Executors are not asked yet: the federated fan-out of §3.3 item 2 is
//! planned, and a streamed search reports the server as its only node.

use std::collections::HashSet;
use std::time::Instant;

use ah_local_db::{
    IndexedTurnKind, MatchTier, SessionIndexHit, SessionIndexQuery, TeamContext, TenantContext,
};
use ah_rest_api_contract::{
    AgentHarborSessionHit, SESSION_SEARCH_DEFAULT_LIMIT, SESSION_SEARCH_LOCAL_NODE,
    SESSION_SEARCH_MAX_LIMIT, SessionExcerptResponse, SessionSearchDone, SessionSearchHit,
    SessionSearchProgress, SessionSearchResponse, SessionSearchUnserved,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use crate::config::DeploymentMode;
use crate::data_access::{ContentRead, ReadKind, ReadRequest, budget::Charge, masking};
use crate::data_auth::{DataPrincipal, SESSION_SEARCH_PATH, data_endpoint_sources};
use crate::error::{ServerError, ServerResult};
use crate::handlers::chat_history::response_bytes;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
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

/// Begin the SDS6 content read of a session search route: the principal's
/// budget is checked (and a human's step-up policy applied) before any
/// content is read, as for the chat-history reads.
///
/// On a multi-tenant server the data-auth layer's `RestCredential` is first
/// attributed to the request's organization and the user the tenant
/// middleware authenticated (`caller`), so the read is charged to that
/// (organization, user)'s ledger and recorded under that user's pseudonym in
/// the organization's chain; it is always masked, since a REST caller is not
/// a human UI and hosted has no step-up.
///
/// # Errors
///
/// What [`crate::data_access::DataAccess::begin_read`] refuses: no data
/// principal (`401`), a needed step-up or an exhausted budget.
async fn begin_session_history_read<'a>(
    state: &'a AppState,
    org_id: &str,
    principal: Option<&DataPrincipal>,
    caller: Option<&AuthenticatedTenantPrincipal>,
    kind: ReadKind,
    resource: &str,
) -> ServerResult<ContentRead<'a>> {
    let attributed = matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        .then(|| principal.cloned().map(|p| p.attributed_to_tenant(org_id, caller)))
        .flatten();
    let principal = attributed.as_ref().or(principal);
    let sources =
        data_endpoint_sources(&axum::http::Method::GET, SESSION_SEARCH_PATH).unwrap_or_default();
    state
        .data_access
        .begin_read(
            &state.db,
            org_id,
            principal,
            ReadRequest {
                sources,
                kind,
                resource,
                search: true,
            },
        )
        .await
}

/// Mask the content fields of a search hit: the title, the snippet and the
/// paths and URLs, any of which can carry a credential.
fn mask_hit(hit: &mut SessionSearchHit, masked: &mut usize) {
    match hit {
        SessionSearchHit::AgentHarbor(hit) => {
            masking::mask_in_place(&mut hit.title, masked);
            masking::mask_in_place(&mut hit.matched_snippet, masked);
            masking::mask_option_in_place(&mut hit.native_file_path, masked);
            masking::mask_option_in_place(&mut hit.working_directory, masked);
            for url in &mut hit.pull_requests {
                masking::mask_in_place(url, masked);
            }
        }
        SessionSearchHit::AgentNative(hit) => {
            masking::mask_in_place(&mut hit.title, masked);
            masking::mask_in_place(&mut hit.matched_snippet, masked);
            masking::mask_in_place(&mut hit.native_file_path, masked);
            masking::mask_option_in_place(&mut hit.working_directory, masked);
        }
    }
}

/// Mask every turn's text and the title of an excerpt.
fn mask_excerpt(excerpt: &mut SessionExcerptResponse, masked: &mut usize) {
    masking::mask_in_place(&mut excerpt.title, masked);
    for window in &mut excerpt.windows {
        for turn in &mut window.turns {
            masking::mask_in_place(&mut turn.text, masked);
        }
    }
}

/// `GET /api/v1/search/sessions`.
pub async fn search_sessions(
    Extension(tenant): Extension<TenantContext>,
    Extension(team): Extension<TeamContext>,
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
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
    let read = begin_session_history_read(
        &state,
        &org_id,
        principal.as_ref().map(|Extension(principal)| principal),
        caller.as_ref().map(|Extension(caller)| caller),
        ReadKind::List,
        "search/sessions",
    )
    .await?;
    let store = session_index::index_store(&state).await?;
    session_index::catch_up(&state, &org_id, CATCH_UP_BUDGET).await?;

    // Ask for more than `limit`: hits the caller may not address are dropped
    // after ranking. The ranking reads the index alone; only the hits
    // returned are read for their snippets and metadata
    // (Encrypted-Chat-History-Database.md, "Search ranks from the index").
    let index_query = SessionIndexQuery {
        query: query.clone(),
        agent: params.agent.clone().filter(|a| !a.trim().is_empty()),
        limit: limit.saturating_mul(4).max(limit + 16),
    };
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    let found = store
        .rank_session_index(tx.as_mut(), &org_id, &index_query)
        .await
        .inspect_err(|error| session_index::count_history_pool_timeout("search", error))
        .map_err(crate::handlers::chat_history::map_chat_history_err)?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    let coverage = SearchCoverage::of(&found);
    let addressable = addressable_sessions(&state, &team, &org_id, &found.hits).await?;
    let ranked: Vec<SessionIndexHit> = found
        .hits
        .into_iter()
        .filter(|hit| addressable.contains(&hit.session_id))
        .take(limit)
        .collect();
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    let ranked = store
        .session_index_hit_details(tx.as_mut(), &org_id, &index_query, ranked)
        .await
        .inspect_err(|error| session_index::count_history_pool_timeout("search", error))
        .map_err(crate::handlers::chat_history::map_chat_history_err)?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    let ranked_ids: Vec<String> = ranked.iter().map(|hit| hit.session_id.clone()).collect();
    let with_snapshots = ah_local_db::SessionStore::for_database(&state.db, &tenant)
        .ids_with_filesystem_snapshots(&ranked_ids)
        .await
        .map_err(|error| {
            ServerError::Internal(format!("reading the sessions' snapshot state: {error}"))
        })?;
    let mut hits: Vec<SessionSearchHit> = ranked
        .into_iter()
        .map(|hit| {
            let has_snapshots = with_snapshots.contains(&hit.session_id);
            hit_of(hit, has_snapshots)
        })
        .collect();
    let mut masked = 0usize;
    if read.masks() {
        for hit in &mut hits {
            mask_hit(hit, &mut masked);
        }
    }
    let items: Vec<String> = hits.iter().map(hit_session_id).collect();
    let charge = Charge {
        sessions: 0,
        snippets: items.len() as u64,
        bytes: response_bytes(&hits)?,
    };
    read.commit(charge, items, masked).await?;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if params.stream.unwrap_or(false) {
        return Ok(stream_response(
            &headers,
            &hits,
            found.truncated,
            elapsed_ms,
            coverage,
        ));
    }
    Ok(Json(SessionSearchResponse {
        query,
        total_hits: hits.len(),
        hits,
        truncated: found.truncated,
        elapsed_ms,
        index_features: coverage.index_features,
        unserved: coverage.unserved,
        suggestions: coverage.suggestions,
    })
    .into_response())
}

/// The hit ids the caller may address: sessions of its tenant (and team,
/// where teams scope sessions), and on a single-user server also the
/// recordings it holds without a session row — except a deleted session's
/// (`crate::session_deletion`), which is in no channel.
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
            if !has_row && !crate::session_deletion::deleted_on(state, id) {
                visible.insert(id.clone());
            }
        }
    }
    Ok(visible)
}

/// The §5 `agent_harbor` hit of one ranked session; `has_filesystem_snapshots`
/// is the session's own snapshot state. The provenance fields are whatever
/// the session's entry states (an imported session's), absent otherwise.
fn hit_of(hit: SessionIndexHit, has_filesystem_snapshots: bool) -> SessionSearchHit {
    let metadata = hit.metadata;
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
        has_filesystem_snapshots,
        native_session_id: metadata.native_session_id,
        native_file_path: metadata.native_path,
        node_hostname: metadata.origin_host,
        working_directory: metadata.working_directory,
        matched_in: hit.matched_kind.map(kind_name),
        pull_requests: metadata.pull_requests,
    }))
}

/// The session a hit names, for the audit record.
fn hit_session_id(hit: &SessionSearchHit) -> String {
    match hit {
        SessionSearchHit::AgentHarbor(hit) => hit.session_id.clone(),
        SessionSearchHit::AgentNative(hit) => hit.session_id.clone(),
    }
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

/// What a search's store could serve (`specs/Encrypted-Chat-History-Database.md`,
/// "Index features are configurable"): its index features, the parts of
/// the query it could not serve fully, and did-you-mean suggestions. The
/// suggestions are vocabulary words of the caller's own tenant.
struct SearchCoverage {
    index_features: Vec<String>,
    unserved: Vec<SessionSearchUnserved>,
    suggestions: Vec<String>,
}

impl SearchCoverage {
    fn of(found: &ah_local_db::SessionIndexSearch) -> Self {
        Self {
            index_features: found.features.iter().map(|f| f.as_str().to_string()).collect(),
            unserved: found
                .unserved
                .iter()
                .map(|part| SessionSearchUnserved {
                    part: part.part.clone(),
                    needs: part.needs.as_str().to_string(),
                    reason: part.reason.clone(),
                })
                .collect(),
            suggestions: found.suggestions.clone(),
        }
    }
}

/// A streamed search (`specs/Federated-Session-Search.md` §3.1): every hit,
/// the server's own progress, and the end.
fn stream_response(
    headers: &HeaderMap,
    hits: &[SessionSearchHit],
    truncated: bool,
    elapsed_ms: u64,
    coverage: SearchCoverage,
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
        index_features: coverage.index_features,
        unserved: coverage.unserved,
        suggestions: coverage.suggestions,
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
///
/// An excerpt is charged as one transcript read: repeated excerpts with
/// different `around` text would otherwise read a whole session without
/// touching the transcript budget.
pub async fn session_excerpt(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    Path(session_id): Path<String>,
    Query(params): Query<SessionExcerptParams>,
) -> ServerResult<Json<SessionExcerptResponse>> {
    let query = validated_query(params.around.as_deref(), "around")?;
    let context = params.context.unwrap_or(2).min(MAX_EXCERPT_CONTEXT);
    let max = params.max.unwrap_or(3).clamp(1, MAX_EXCERPT_WINDOWS);
    let org_id = tenant.org_id().as_str().to_string();
    let resource = format!("sessions/{session_id}/excerpt");
    let read = begin_session_history_read(
        &state,
        &org_id,
        principal.as_ref().map(|Extension(principal)| principal),
        caller.as_ref().map(|Extension(caller)| caller),
        ReadKind::Transcript,
        &resource,
    )
    .await?;
    let allow_unscoped = indexes_rowless_recordings(&state);
    let has_row = state
        .session_store
        .get_session_for_tenant(&session_id, &org_id, allow_unscoped)
        .await
        .map_err(|error| ServerError::Internal(format!("looking up the session: {error}")))?
        .is_some();
    // A deleted session's recording stays on disk; it is not a session.
    let has_recording = state
        .config
        .recordings_dir
        .as_ref()
        .is_some_and(|dir| crate::ahr_events::events_ahr_path(dir, &session_id).exists())
        && !crate::session_deletion::deleted_on(&state, &session_id);
    if !(has_row || (allow_unscoped && has_recording)) {
        return Err(ServerError::SessionNotFound(session_id));
    }
    let store = session_index::index_store(&state).await?;
    session_index::refresh_session(&state, &store, &org_id, &session_id, has_row).await?;
    let mut excerpt = excerpt_of(&state, &store, &org_id, &session_id, &query, context, max)
        .await?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.clone()))?;
    let mut masked = 0usize;
    if read.masks() {
        mask_excerpt(&mut excerpt, &mut masked);
    }
    let charge = Charge {
        sessions: 1,
        snippets: 0,
        bytes: response_bytes(&excerpt)?,
    };
    read.commit(charge, vec![excerpt.session_id.clone()], masked).await?;
    Ok(Json(excerpt))
}

async fn excerpt_of(
    state: &AppState,
    store: &session_index::IndexStore,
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
        .inspect_err(|error| session_index::count_history_pool_timeout("search", error))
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
