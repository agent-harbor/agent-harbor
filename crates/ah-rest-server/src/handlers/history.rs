// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The history conversation model over REST (Sensitive Data Sources SDS8;
//! `specs/Sensitive-Data-Sources.md` § "Delivery to agents" and § "History
//! conversation model and delivery as implemented (SDS8)").
//!
//! These are the endpoints `ah history` and `ah mcp history` call, with the
//! session's capability token inside a session and a connection-bound GUI
//! token outside one:
//!
//! - `GET /api/v1/history/sources`: the sources the caller may read, with
//!   conversation counts per partition;
//! - `GET /api/v1/history/conversations?source=&partition=&participant=&platform=&after=&before=&limit=`:
//!   conversations, most recently active first;
//! - `GET /api/v1/history/search?q=&…`: FTS5 search across the sources;
//! - `GET /api/v1/history/conversations/{id}`: one normalized transcript;
//! - `GET /api/v1/history/conversations/{id}/thread?message=&before=&after=`:
//!   the messages around one message.
//!
//! Unlike `/api/v1/chat-history`, which serves both history sources at once
//! and so admits only a token granting both, this tree serves **each source
//! separately**: a session reads exactly the sources its token lists and the
//! configuration offers to agents, and nothing of the others, not even by
//! id. Every read goes through `crate::data_access` like every other content
//! read: the source's governance (refused before anything is loaded, and
//! recorded in the session's governing set before anything is served), the
//! read budget, masking (always, for an agent) and the hash-chained audit.

use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, HISTORY_MODEL_SOURCES, HistoryConversations,
    HistorySearchResults, HistorySources, HistoryThread, SESSION_HISTORY_SOURCE, ThreadBounds,
};
use ah_local_db::history::{
    ContentFilter, HistoryError, HistoryFilter, HistoryStore, Unfiltered, filter_conversation,
    filter_transcript, query::HistoryQuery,
};
use ah_local_db::{TeamContext, TenantContext};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;

pub use super::chat_history::HistoryAudience;
use super::chat_history::{
    attributed_principal, audit_org, index_recorded_sessions, map_chat_history_err,
    open_backend_for_tenant, response_bytes,
};
use crate::data_access::{ContentRead, ReadKind, ReadRequest, budget::Charge, masking};
use crate::data_auth::DataPrincipal;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The most conversations a listing returns.
pub const MAX_LIST_LIMIT: usize = 200;
/// The conversations a listing returns by default.
pub const DEFAULT_LIST_LIMIT: usize = 50;
/// The hits a search returns by default.
pub const DEFAULT_SEARCH_LIMIT: usize = 20;

/// The filter parameters every history read takes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistoryFilterParams {
    /// Comma-separated sources (`llm-chat-history,session-history`); all the
    /// caller may read when absent.
    pub source: Option<String>,
    /// One partition (`<platform>:<account>`).
    pub partition: Option<String>,
    /// A participant's name or account (case-insensitive substring).
    pub participant: Option<String>,
    /// One platform (`chatgpt`, an agent's name).
    pub platform: Option<String>,
    /// Conversations active at or after this RFC 3339 instant.
    pub after: Option<String>,
    /// Conversations begun at or before this RFC 3339 instant.
    pub before: Option<String>,
}

/// `GET /api/v1/history/conversations` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistoryListParams {
    pub source: Option<String>,
    pub partition: Option<String>,
    pub participant: Option<String>,
    pub platform: Option<String>,
    pub after: Option<String>,
    pub before: Option<String>,
    pub limit: Option<usize>,
}

/// `GET /api/v1/history/search` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistorySearchParams {
    /// The query (`crate`-level docs of `ah_local_db::history::query`).
    pub q: Option<String>,
    pub source: Option<String>,
    pub partition: Option<String>,
    pub participant: Option<String>,
    pub platform: Option<String>,
    pub after: Option<String>,
    pub before: Option<String>,
    pub limit: Option<usize>,
}

/// `GET /api/v1/history/conversations/{id}/thread` parameters.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistoryThreadParams {
    /// The anchor message's id.
    pub message: Option<String>,
    /// Messages before the anchor (at most 50).
    pub before: Option<u32>,
    /// Messages after the anchor (at most 50).
    pub after: Option<u32>,
    pub source: Option<String>,
}

impl HistoryListParams {
    fn filter(&self) -> HistoryFilterParams {
        HistoryFilterParams {
            source: self.source.clone(),
            partition: self.partition.clone(),
            participant: self.participant.clone(),
            platform: self.platform.clone(),
            after: self.after.clone(),
            before: self.before.clone(),
        }
    }
}

impl HistorySearchParams {
    fn filter(&self) -> HistoryFilterParams {
        HistoryFilterParams {
            source: self.source.clone(),
            partition: self.partition.clone(),
            participant: self.participant.clone(),
            platform: self.platform.clone(),
            after: self.after.clone(),
            before: self.before.clone(),
        }
    }
}

/// The daemon's masking as the history store's content filter.
#[derive(Debug, Clone, Copy, Default)]
pub struct DaemonMasking;

impl ContentFilter for DaemonMasking {
    fn apply(&self, text: &str) -> (String, usize) {
        masking::mask_text(text)
    }
}

fn instant(name: &str, raw: Option<&str>) -> ServerResult<Option<chrono::DateTime<chrono::Utc>>> {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map(|raw| {
            ah_local_db::chat_history::parse_chat_timestamp(raw).ok_or_else(|| {
                ServerError::BadRequest(format!("`{name}` is not an RFC 3339 instant: {raw:?}"))
            })
        })
        .transpose()
}

fn non_empty(raw: &Option<String>) -> Option<String> {
    raw.as_deref().map(str::trim).filter(|raw| !raw.is_empty()).map(str::to_string)
}

/// The sources a request asks for: the `source` parameter, each one a
/// source the conversation model serves.
fn requested_sources(raw: Option<&str>) -> ServerResult<Option<Vec<&'static str>>> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let mut sources = Vec::new();
    for name in raw.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        let Some(source) = HISTORY_MODEL_SOURCES.iter().copied().find(|known| *known == name)
        else {
            return Err(ServerError::BadRequest(format!(
                "`{name}` is not a history source; the history serves {}",
                HISTORY_MODEL_SOURCES.join(", ")
            )));
        };
        if !sources.contains(&source) {
            sources.push(source);
        }
    }
    Ok((!sources.is_empty()).then_some(sources))
}

/// The sources a read covers, for `principal`.
///
/// An agent session reads only what its token lists: asking for another
/// source is `403 data-source-not-granted`. Without an explicit request it
/// reads the token's history sources the configuration still offers; when
/// none is offered any more, the token's sources are read so that the
/// governance check refuses them (audited, `403`). A human reads what it
/// asks for, every source by default.
///
/// # Errors
///
/// `400` for an unknown source, `403` for a source the token does not list.
pub fn effective_sources(
    state: &AppState,
    principal: Option<&DataPrincipal>,
    requested: Option<&str>,
) -> ServerResult<Vec<&'static str>> {
    let requested = requested_sources(requested)?;
    let Some(DataPrincipal::AgentSession { sources, .. }) = principal else {
        return Ok(requested.unwrap_or_else(|| HISTORY_MODEL_SOURCES.to_vec()));
    };
    let granted: Vec<&'static str> = HISTORY_MODEL_SOURCES
        .iter()
        .copied()
        .filter(|source| sources.iter().any(|granted| granted == source))
        .collect();
    if let Some(requested) = requested {
        let missing: Vec<&str> =
            requested.iter().copied().filter(|source| !granted.contains(source)).collect();
        if !missing.is_empty() {
            return Err(ServerError::DataSourceNotGranted(format!(
                "the session is not granted {}",
                missing.join(", ")
            )));
        }
        return Ok(requested);
    }
    if granted.is_empty() {
        return Err(ServerError::DataSourceNotGranted(
            "the session is not granted any history source".to_string(),
        ));
    }
    let policy = state.data_access.policy();
    let offered: Vec<&'static str> = granted
        .iter()
        .copied()
        .filter(|source| policy.offers_to_agents(source))
        .collect();
    Ok(if offered.is_empty() { granted } else { offered })
}

/// The store filter of a request over `sources`.
fn store_filter(sources: &[&str], params: &HistoryFilterParams) -> ServerResult<HistoryFilter> {
    let after = instant("after", params.after.as_deref())?;
    let before = instant("before", params.before.as_deref())?;
    if let (Some(after), Some(before)) = (after, before) {
        if after > before {
            return Err(ServerError::BadRequest(
                "`after` is later than `before`".to_string(),
            ));
        }
    }
    Ok(HistoryFilter {
        sources: sources.iter().map(|s| (*s).to_string()).collect(),
        partition: non_empty(&params.partition),
        participant: non_empty(&params.participant),
        platform: non_empty(&params.platform),
        after,
        before,
    })
}

/// The history store of the request's tenant and member (FSA12), with the
/// tenant's recorded coding sessions indexed first when `session-history` is
/// read. `principal` must already be attributed ([`attributed_principal`]).
async fn open_history(
    state: &AppState,
    principal: Option<&DataPrincipal>,
    tenant: Option<&Extension<TenantContext>>,
    audience: &HistoryAudience,
    sources: &[&str],
) -> ServerResult<Box<dyn HistoryStore>> {
    let backend = open_backend_for_tenant(state, tenant, principal, audience).await?;
    if sources.contains(&SESSION_HISTORY_SOURCE) {
        let _ = index_recorded_sessions(state, backend.sessions().scope().org_id()).await;
    }
    Ok(backend.history())
}

fn map_history_err(error: HistoryError) -> ServerError {
    match error {
        HistoryError::Store(error) => map_chat_history_err(error),
        HistoryError::InvalidQuery(message) => ServerError::BadRequest(message),
        HistoryError::UnsupportedSource(source) => {
            ServerError::BadRequest(format!("the history store does not hold {source} yet"))
        }
        other => ServerError::Internal(format!("history store: {other}")),
    }
}

/// Begin a governed, budgeted, audited read of `sources`.
async fn begin<'a>(
    state: &'a AppState,
    principal: Option<&DataPrincipal>,
    tenant: Option<&Extension<TenantContext>>,
    sources: &[&str],
    kind: ReadKind,
    resource: &str,
    search: bool,
) -> ServerResult<ContentRead<'a>> {
    state
        .data_access
        .begin_read(
            &state.db,
            &audit_org(tenant),
            principal,
            ReadRequest {
                sources,
                kind,
                resource,
                search,
            },
        )
        .await
}

/// `GET /api/v1/history/sources`
///
/// No message content, but partition names are account names, so the read
/// is governed and audited like any other, and charged its bytes.
pub async fn get_sources(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
    Query(params): Query<HistoryFilterParams>,
) -> ServerResult<Json<HistorySources>> {
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(p)| p),
        &audience,
    );
    let principal = principal.as_ref();
    let sources = effective_sources(&state, principal, params.source.as_deref())?;
    let filter = store_filter(&sources, &params)?;
    let read = begin(
        &state,
        principal,
        tenant.as_ref(),
        &sources,
        ReadKind::List,
        "history/sources",
        false,
    )
    .await?;
    let store = open_history(&state, principal, tenant.as_ref(), &audience, &sources).await?;
    let mut response = store.sources(&filter).await.map_err(map_history_err)?;
    let mut masked = 0usize;
    if read.masks() {
        for source in &mut response.sources {
            for partition in &mut source.partitions {
                masking::mask_in_place(&mut partition.partition, &mut masked);
            }
        }
    }
    let items = response.sources.iter().map(|source| source.source.clone()).collect();
    let charge = Charge {
        sessions: 0,
        snippets: 0,
        bytes: response_bytes(&response)?,
    };
    read.commit(charge, items, masked).await?;
    Ok(Json(response))
}

/// `GET /api/v1/history/conversations`
///
/// Every conversation listed is a snippet against the read budget (its
/// title is content).
pub async fn list_conversations(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
    Query(params): Query<HistoryListParams>,
) -> ServerResult<Json<HistoryConversations>> {
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(p)| p),
        &audience,
    );
    let principal = principal.as_ref();
    let sources = effective_sources(&state, principal, params.source.as_deref())?;
    let filter = store_filter(&sources, &params.filter())?;
    let limit = params.limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT);
    let read = begin(
        &state,
        principal,
        tenant.as_ref(),
        &sources,
        ReadKind::List,
        "history/conversations",
        false,
    )
    .await?;
    let store = open_history(&state, principal, tenant.as_ref(), &audience, &sources).await?;
    let mut conversations = store.conversations(&filter, limit).await.map_err(map_history_err)?;
    let mut masked = 0usize;
    if read.masks() {
        for conversation in &mut conversations {
            filter_conversation(conversation, &DaemonMasking, &mut masked);
        }
    }
    let response = HistoryConversations { conversations };
    let items: Vec<String> = response.conversations.iter().map(|c| c.id.clone()).collect();
    let charge = Charge {
        sessions: 0,
        snippets: items.len() as u64,
        bytes: response_bytes(&response)?,
    };
    read.commit(charge, items, masked).await?;
    Ok(Json(response))
}

/// What a search returns before it is charged: the response and the
/// secrets masked in it.
pub struct SearchServed {
    /// The response.
    pub results: HistorySearchResults,
    /// Secrets masked in what was indexed and returned.
    pub masked: usize,
}

/// Search `sources` for `principal`, through the governed read path, and
/// commit the read. Shared by `GET /api/v1/history/search` and the live
/// chat tools (`crate::handlers::chat_tools`).
///
/// # Errors
///
/// `400` for an invalid query or filter, the read path's refusals (`403`,
/// `429`, `503`) and the store's failures.
// The reader (principal, tenant, audience) and the query (sources, query,
// filter, limit) are each what one caller resolved; bundling them would only
// move the same eight values into a struct built at each of the two calls.
#[allow(clippy::too_many_arguments)]
pub async fn search_for(
    state: &AppState,
    principal: Option<&DataPrincipal>,
    tenant: Option<&Extension<TenantContext>>,
    audience: &HistoryAudience,
    sources: &[&str],
    query: &HistoryQuery,
    filter_params: &HistoryFilterParams,
    limit: usize,
) -> ServerResult<SearchServed> {
    let filter = store_filter(sources, filter_params)?;
    let read = begin(
        state,
        principal,
        tenant,
        sources,
        ReadKind::List,
        "history/search",
        true,
    )
    .await?;
    let store = open_history(state, principal, tenant, audience, sources).await?;
    let content: &dyn ContentFilter = if read.masks() {
        &DaemonMasking
    } else {
        &Unfiltered
    };
    let outcome = store.search(query, &filter, limit, content).await.map_err(map_history_err)?;
    let results = HistorySearchResults {
        query: query.raw().to_string(),
        sources: sources.iter().map(|s| (*s).to_string()).collect(),
        hits: outcome.hits,
    };
    let items: Vec<String> = results.hits.iter().map(|hit| hit.conversation.id.clone()).collect();
    let charge = Charge {
        sessions: 0,
        snippets: items.len() as u64,
        bytes: response_bytes(&results)?,
    };
    read.commit(charge, items, outcome.masked).await?;
    Ok(SearchServed {
        results,
        masked: outcome.masked,
    })
}

/// `GET /api/v1/history/search?q=…`
///
/// Every hit is a snippet against the read budget. Content is masked before
/// it is indexed for a caller whose content is masked, so a secret can be
/// neither matched nor quoted.
pub async fn search(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
    Query(params): Query<HistorySearchParams>,
) -> ServerResult<Json<HistorySearchResults>> {
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(p)| p),
        &audience,
    );
    let principal = principal.as_ref();
    let raw = params.q.as_deref().unwrap_or_default();
    // Validated before anything is read, like every other parameter.
    let query = HistoryQuery::parse(raw).map_err(map_history_err)?;
    let sources = effective_sources(&state, principal, params.source.as_deref())?;
    let limit = params
        .limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, ah_local_db::history::MAX_SEARCH_LIMIT);
    let served = search_for(
        &state,
        principal,
        tenant.as_ref(),
        &audience,
        &sources,
        &query,
        &params.filter(),
        limit,
    )
    .await?;
    Ok(Json(served.results))
}

/// The transcript `id`, read through the governed path and masked.
async fn read_transcript<'a>(
    state: &'a AppState,
    principal: Option<&DataPrincipal>,
    tenant: Option<&Extension<TenantContext>>,
    audience: &HistoryAudience,
    sources: &[&str],
    id: &str,
    resource: &str,
) -> ServerResult<(ContentReadGuard<'a>, ConversationTranscript)> {
    let filter = HistoryFilter {
        sources: sources.iter().map(|s| (*s).to_string()).collect(),
        ..HistoryFilter::default()
    };
    let read = begin(
        state,
        principal,
        tenant,
        sources,
        ReadKind::Transcript,
        resource,
        false,
    )
    .await?;
    let store = open_history(state, principal, tenant, audience, sources).await?;
    // A conversation of a source the caller may not read is not found: its
    // existence is not disclosed either.
    let transcript =
        store.transcript(id, &filter).await.map_err(map_history_err)?.ok_or_else(|| {
            ServerError::NotFound(format!("no conversation {id} in {}", sources.join(", ")))
        })?;
    let masks = read.masks();
    let mut masked = 0usize;
    let transcript = if masks {
        filter_transcript(transcript, &DaemonMasking, &mut masked)
    } else {
        transcript
    };
    Ok((ContentReadGuard { read, masked }, transcript))
}

/// A read that is begun and must be committed with what it serves.
struct ContentReadGuard<'a> {
    read: ContentRead<'a>,
    masked: usize,
}

impl ContentReadGuard<'_> {
    async fn commit_transcript(self, id: String, bytes: u64) -> ServerResult<()> {
        let charge = Charge {
            sessions: 1,
            snippets: 0,
            bytes,
        };
        self.read.commit(charge, vec![id], self.masked).await
    }
}

/// `GET /api/v1/history/conversations/{id}`
///
/// One transcript against the read budget, masked unless the caller's
/// masking is lifted, and audited.
pub async fn get_conversation(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
    Path(id): Path<String>,
    Query(params): Query<HistoryFilterParams>,
) -> ServerResult<Json<ConversationTranscript>> {
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(p)| p),
        &audience,
    );
    let principal = principal.as_ref();
    let sources = effective_sources(&state, principal, params.source.as_deref())?;
    let resource = format!("history/conversations/{id}");
    let (guard, transcript) = read_transcript(
        &state,
        principal,
        tenant.as_ref(),
        &audience,
        &sources,
        &id,
        &resource,
    )
    .await?;
    let bytes = response_bytes(&transcript)?;
    guard.commit_transcript(transcript.conversation.id.clone(), bytes).await?;
    Ok(Json(transcript))
}

/// `GET /api/v1/history/conversations/{id}/thread?message=&before=&after=`
///
/// Charged as a transcript: the window is part of one conversation.
pub async fn get_thread(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
    Path(id): Path<String>,
    Query(params): Query<HistoryThreadParams>,
) -> ServerResult<Json<HistoryThread>> {
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(p)| p),
        &audience,
    );
    let principal = principal.as_ref();
    let anchor = non_empty(&params.message).ok_or_else(|| {
        ServerError::BadRequest("`message` (the anchor message's id) is required".to_string())
    })?;
    let bounds = ThreadBounds::clamped(params.before, params.after);
    let sources = effective_sources(&state, principal, params.source.as_deref())?;
    let resource = format!("history/conversations/{id}/thread");
    let (guard, transcript) = read_transcript(
        &state,
        principal,
        tenant.as_ref(),
        &audience,
        &sources,
        &id,
        &resource,
    )
    .await?;
    let thread = HistoryThread::around(transcript, &anchor, bounds).ok_or_else(|| {
        ServerError::NotFound(format!("conversation {id} has no message {anchor}"))
    })?;
    let bytes = response_bytes(&thread)?;
    guard.commit_transcript(thread.conversation.id.clone(), bytes).await?;
    Ok(Json(thread))
}

/// The conversation with `id` among `conversations` (the chat tools'
/// recent-history lookup by room).
pub fn find_by_platform_id<'a>(
    conversations: &'a [Conversation],
    room: &str,
) -> Option<&'a Conversation> {
    conversations.iter().find(|conversation| {
        conversation.id == room || conversation.platform_conversation_id.as_deref() == Some(room)
    })
}

/// The transcript of the conversation `room` names (its id or its platform
/// id) among `sources`, read through the governed path: what
/// `chat_recent_history` adds from the history for a granted session.
///
/// # Errors
///
/// As [`search_for`].
pub async fn recent_messages_for(
    state: &AppState,
    principal: Option<&DataPrincipal>,
    tenant: Option<&Extension<TenantContext>>,
    audience: &HistoryAudience,
    sources: &[&str],
    room: &str,
    limit: usize,
) -> ServerResult<Option<ConversationTranscript>> {
    let filter = HistoryFilter {
        sources: sources.iter().map(|s| (*s).to_string()).collect(),
        ..HistoryFilter::default()
    };
    let read = begin(
        state,
        principal,
        tenant,
        sources,
        ReadKind::Transcript,
        &format!("history/recent/{room}"),
        false,
    )
    .await?;
    let store = open_history(state, principal, tenant, audience, sources).await?;
    let mut transcript = store.transcript(room, &filter).await.map_err(map_history_err)?;
    if transcript.is_none() {
        let listed = store
            .conversations(&filter, ah_local_db::history::MAX_SCAN)
            .await
            .map_err(map_history_err)?;
        if let Some(found) = find_by_platform_id(&listed, room) {
            transcript = store.transcript(&found.id, &filter).await.map_err(map_history_err)?;
        }
    }
    let Some(mut transcript) = transcript else {
        // Nothing served, nothing charged; the read is not committed.
        return Ok(None);
    };
    let start = transcript.messages.len().saturating_sub(limit);
    transcript.messages.drain(..start);
    let mut masked = 0usize;
    if read.masks() {
        transcript = filter_transcript(transcript, &DaemonMasking, &mut masked);
    }
    let charge = Charge {
        sessions: 1,
        snippets: 0,
        bytes: response_bytes(&transcript)?,
    };
    read.commit(charge, vec![transcript.conversation.id.clone()], masked).await?;
    Ok(Some(transcript))
}

/// `POST /api/v1/history/sync` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistorySyncRequest {
    /// The configured accounts to sync (`[history-accounts.<name>]`); every
    /// account when empty or absent.
    #[serde(default)]
    pub accounts: Vec<String>,
}

/// `POST /api/v1/history/sync` response.
#[derive(Debug, Clone, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySyncResponse {
    /// One report per account, in the order synced.
    pub accounts: Vec<ah_history_adapters::SyncReport>,
}

/// `POST /api/v1/history/sync` (SDS9): run the history adapters of the
/// configured accounts, in the daemon, outside every sandbox
/// (`crate::history_sync`).
///
/// Only a human UI may start a sync: it makes the daemon sign in to the
/// user's accounts with credentials from the vault and write their history,
/// which no agent session (whatever it is granted) and no REST client may
/// cause. The response is the outcome per account (counts and failure
/// kinds, never content or a credential), and every sync is audited
/// (`data-source.sync`).
///
/// # Errors
///
/// `403` for any principal but a human UI, `404` for an account the
/// configuration does not define, `503` when the history store is not
/// available.
pub async fn post_sync(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    body: Option<Json<HistorySyncRequest>>,
) -> ServerResult<Json<HistorySyncResponse>> {
    let principal = match principal.as_ref().map(|Extension(p)| p) {
        Some(principal @ DataPrincipal::HumanUi { .. }) => principal.clone(),
        _ => {
            return Err(ServerError::Forbidden(
                "only the user, through a human UI, may sync the history adapters' accounts"
                    .to_string(),
            ));
        }
    };
    let request = body.map(|Json(body)| body).unwrap_or_default();
    let policy = state.data_access.policy();
    let configured = policy.history_accounts();
    let selected: Vec<&ah_config_types::data_sources::history_accounts::HistoryAccount> =
        if request.accounts.is_empty() {
            configured.iter().collect()
        } else {
            let mut selected = Vec::new();
            for name in &request.accounts {
                let account = configured.get(name).ok_or_else(|| {
                    ServerError::NotFound(format!(
                        "no history account {name:?} is configured ([history-accounts.{name}] in \
                         your own configuration)"
                    ))
                })?;
                if !selected.iter().any(
                    |a: &&ah_config_types::data_sources::history_accounts::HistoryAccount| {
                        a.name == account.name
                    },
                ) {
                    selected.push(account);
                }
            }
            selected
        };
    // `sync` stays daemon-only: the adapters run with the daemon's vault
    // credentials, so a multi-tenant server answers `501`
    // (Encrypted-Chat-History-Database.md "Tenant-scoped history", "Routes").
    // The refusal is the route's own: the history store itself is served on
    // a multi-tenant server.
    if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) {
        return Err(ServerError::NotImplemented(
            "the history adapters sync only on a single-user server".to_string(),
        ));
    }
    let store = open_backend_for_tenant(
        &state,
        tenant.as_ref(),
        Some(&principal),
        &HistoryAudience::default(),
    )
    .await?
    .history();
    let reports = state.data_access.history_sync().sync(store.as_ref(), &selected).await;
    let org = audit_org(tenant.as_ref());
    let audited = crate::data_access::audit_principal(&principal);
    for report in &reports {
        let outcome = if report.status == "synced" {
            ah_local_db::PolicyDecisionOutcome::Allow
        } else {
            ah_local_db::PolicyDecisionOutcome::Deny
        };
        let detail = crate::data_access::audit::SyncDetail {
            principal: audited.clone(),
            account: report.account.clone(),
            platform: report.platform.clone(),
            source: report.source.clone(),
            status: report.status.clone(),
            error_kind: report.error_kind.clone(),
            written: report.written,
        };
        let resource = format!("history/sync/{}", report.account);
        if let Err(error) = crate::data_access::audit::append(
            &state.db,
            &org,
            &audited,
            crate::data_access::audit::AuditEntry {
                verb: crate::data_access::audit::VERB_SYNC,
                resource: Some(&resource),
                outcome,
                reason_code: report.error_kind.as_deref().unwrap_or("synced"),
            },
            &detail,
        )
        .await
        {
            tracing::error!(%error, "could not audit a history sync");
        }
    }
    Ok(Json(HistorySyncResponse { accounts: reports }))
}
