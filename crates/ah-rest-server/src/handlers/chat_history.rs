// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified Encrypted Session & Chat History REST API endpoints.
//!
//! Exposes the local/daemon [`EncryptedChatHistoryStore`] over REST so the
//! WebUI, Slint UI, TUI, and CLI can browse and search both **coding sessions**
//! (`session_kind = "coding"`) and **chat sessions** (`session_kind = "chat"`)
//! through a single encrypted store, searched by FTS5 inside the encrypted
//! database and ranked by BM25 (see `specs/Encrypted-Chat-History-Database.md`
//! §7).
//!
//! # Endpoints
//!
//! - `GET /api/v1/chat-history/status` — Summary counts and backfill cursors.
//! - `GET /api/v1/chat-history/sessions?q=&kind=&provider=&not_provider=&account=&profile=&origin=&model=&after=&before=&has=&limit=` —
//!   List or keyword-search unified coding and chat sessions with the
//!   structured filters of [`filters`].
//! - `GET /api/v1/chat-history/facets` — Filter values with counts, for completion.
//! - `GET /api/v1/chat-history/sessions/:id` — Fetch decrypted conversation turns
//!   and metadata for a single session.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

mod filters;
pub use filters::{ChatHistorySessionsParams, SessionsRequest, get_facets, sessions_response};

use crate::data_access::{ReadKind, ReadRequest, budget::Charge, masking};
use crate::data_auth::DataPrincipal;
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use ah_local_db::history::{
    ChatSessionStore, CodingSessionGate, HistoryBackend, NoCodingSessions, PgContentStore,
    open_history_backend_with,
};
use ah_local_db::{
    BackfillCursor, ChatCitation, ChatHistoryError, ChatOrigin, ChatOriginFilter, ChatRole,
    DatabaseBackend, DecryptedChatSession, EncryptedChatHistoryStore, HistoryScope,
    SINGLE_USER_OWNER, SessionKind, SessionKindFilter,
};
use ah_local_db::{TeamContext, TenantContext};

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use tracing::warn;

// =============================================================================
// Request / Response DTOs
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatHistorySessionItem {
    pub id: String,
    pub session_id: String,
    pub session_kind: SessionKind,
    pub provider: String,
    pub profile_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    pub external_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub origin: ChatOrigin,
    pub title: String,
    pub preview_snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_snippet: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub turn_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_path: Option<String>,
    pub encrypted_at_rest: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatHistorySessionsResponse {
    pub items: Vec<ChatHistorySessionItem>,
    pub sessions: Vec<ChatHistorySessionItem>,
    pub total: usize,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatHistoryTurnDto {
    pub turn_index: u32,
    pub role: ChatRole,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Sources the turn cites, numbered as the `[n]` markers in `content`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<ChatCitation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatHistorySessionDetailResponse {
    pub id: String,
    pub session_id: String,
    pub session_kind: SessionKind,
    pub provider: String,
    pub profile_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    pub external_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_conversation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub origin: ChatOrigin,
    pub title: String,
    pub preview_snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub tags: Vec<String>,
    pub extra_metadata: BTreeMap<String, String>,
    pub turn_count: usize,
    pub uncompressed_bytes: usize,
    pub compressed_bytes: usize,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_path: Option<String>,
    pub encrypted_at_rest: bool,
    pub turns: Vec<ChatHistoryTurnDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatHistoryStatusResponse {
    pub enabled: bool,
    pub total_sessions: usize,
    pub chat_sessions: usize,
    pub coding_sessions: usize,
    pub cursors: Vec<BackfillCursor>,
}

// =============================================================================
// Helpers
// =============================================================================

pub(crate) fn map_chat_history_err(err: ChatHistoryError) -> ServerError {
    match err {
        ChatHistoryError::KeyUnavailable(reason) => ServerError::HistoryUnavailable(reason),
        ChatHistoryError::ScopeRefused(reason) => ServerError::Forbidden(reason),
        other => ServerError::Internal(format!("Encrypted chat history error: {other}")),
    }
}

/// The tenant and member a history request reaches (FSA12,
/// `specs/Encrypted-Chat-History-Database.md` "Tenant-scoped history",
/// "The model"): the tenant middleware's [`TenantContext`] (tenant zero on a
/// single-user server), and the authenticated platform user of a
/// multi-tenant REST credential. Every principal of a single-user server is
/// its one user, written `''` ([`SINGLE_USER_OWNER`]). Both come from the
/// request's credential, never from a parameter.
///
/// # Errors
///
/// `403` for a multi-tenant credential that names no user (an `AhSdkToken`):
/// it has no member, so no personal history; and for a tenant or member that
/// is not a usable id (empty, or with a control character).
pub(crate) fn request_history_scope(
    tenant: Option<&Extension<TenantContext>>,
    principal: Option<&DataPrincipal>,
) -> ServerResult<HistoryScope> {
    let member = match principal {
        Some(DataPrincipal::TenantRestCredential {
            user_id: Some(user_id),
            ..
        }) => user_id.as_str(),
        Some(DataPrincipal::TenantRestCredential { user_id: None, .. }) => {
            return Err(ServerError::Forbidden(
                "the credential names no user, so it has no personal history".to_string(),
            ));
        }
        _ => SINGLE_USER_OWNER,
    };
    HistoryScope::new(audit_org(tenant), member).map_err(|error| {
        ServerError::Forbidden(format!("the history scope is not usable: {error}"))
    })
}

/// Who a history request is, beyond its principal and its tenant: the
/// authenticated caller the tenant middleware resolved (its platform user)
/// and the team the request is scoped to. Both come from the request's
/// credential, never from a parameter (FSA12, "The model").
#[derive(Debug, Clone, Default)]
pub struct HistoryAudience {
    pub(crate) caller: Option<AuthenticatedTenantPrincipal>,
    pub(crate) team: Option<TeamContext>,
}

impl HistoryAudience {
    /// The audience of a request, from its extensions.
    pub(crate) fn of(
        caller: Option<Extension<AuthenticatedTenantPrincipal>>,
        team: Option<Extension<TeamContext>>,
    ) -> Self {
        Self {
            caller: caller.map(|Extension(caller)| caller),
            team: team.map(|Extension(team)| team),
        }
    }
}

/// The principal a history read is attributed to: on a multi-tenant server
/// the REST credential becomes the request's tenant and authenticated user
/// (`DataPrincipal::attributed_to_tenant`), as session search attributes
/// it, so the read is budgeted per (organization, user), audited under the
/// user's pseudonym (FSA11) and scoped to that user's history
/// ([`request_history_scope`]); every other principal, and every principal
/// of a single-user server, is returned as it is.
pub(crate) fn attributed_principal(
    state: &AppState,
    tenant: Option<&Extension<TenantContext>>,
    principal: Option<&DataPrincipal>,
    audience: &HistoryAudience,
) -> Option<DataPrincipal> {
    let principal = principal.cloned()?;
    if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) {
        Some(principal.attributed_to_tenant(&audit_org(tenant), audience.caller.as_ref()))
    } else {
        Some(principal)
    }
}

/// The team filter of a multi-tenant history read (FSA12, "Visibility"):
/// the coding sessions the caller may see are those
/// `GET /api/v1/search/sessions` would let it address, the sessions of its
/// tenant and, where teams scope sessions, of its team
/// (`existing_session_ids_for_team`).
struct TeamSessionGate {
    sessions: Arc<dyn crate::models::SessionStore>,
    org_id: String,
    team: Option<String>,
}

#[async_trait::async_trait]
impl CodingSessionGate for TeamSessionGate {
    async fn admitted(&self, session_ids: &[String]) -> Result<BTreeSet<String>, String> {
        self.sessions
            .existing_session_ids_for_team(session_ids, &self.org_id, self.team.as_deref(), false)
            .await
            .map(|ids| ids.into_iter().collect())
            .map_err(|error| error.to_string())
    }
}

/// Open the history store of the request's tenant and member over SQLite,
/// under the master key from `state.chat_history_keys` (FSA12: this replaced
/// `open_store_for_state`, which opened the one personal history).
///
/// On a single-user server that is tenant zero's one member, and every
/// route behaves as before. A store over SQLite refuses any other tenant or
/// member (`403`, [`EncryptedChatHistoryStore::for_scope`]), which is what a
/// member of a multi-tenant server over SQLite gets: such a database holds
/// tenant zero's one member only. A server over PostgreSQL opens the content
/// store instead ([`open_backend_for_tenant`]).
///
/// There is no fallback key: when the key cannot be loaded every history
/// endpoint answers `503 history-unavailable` with the reason
/// (`specs/Encrypted-Chat-History-Database.md` § Known Defects item 2, fixed
/// by SDS1). Content sealed under a constant key would be plaintext in all
/// but name.
pub(crate) async fn open_store_for_tenant(
    state: &AppState,
    tenant: Option<&Extension<TenantContext>>,
    principal: Option<&DataPrincipal>,
) -> ServerResult<EncryptedChatHistoryStore> {
    let scope = request_history_scope(tenant, principal)?;
    let pool = state.db.pool().clone();
    let store =
        EncryptedChatHistoryStore::open_with_key_source(pool, state.chat_history_keys.clone())
            .await
            .map_err(|err| {
                if let ChatHistoryError::KeyUnavailable(reason) = &err {
                    warn!(reason = %reason, "chat history is unavailable: no master key");
                }
                map_chat_history_err(err)
            })?;
    store.for_scope(scope).await.map_err(map_chat_history_err)
}

/// [`open_backend_for_tenant`] behind the chat-session seam
/// (`ah_local_db::history::ChatSessionStore`, SDS3 cutover step 2): the
/// readers that need only a session's record read through it, so they move
/// to `history.sqlite` with the seam, and to the PostgreSQL content store
/// on a server over PostgreSQL (`specs/Encrypted-Chat-History-Database.md`
/// § "Page-level encryption of the history database (SDS2, SDS3)", "The
/// chat-session records"; "The chat-session seam on PostgreSQL").
pub(crate) async fn open_session_store_for_tenant(
    state: &AppState,
    tenant: Option<&Extension<TenantContext>>,
    principal: Option<&DataPrincipal>,
    audience: &HistoryAudience,
) -> ServerResult<Box<dyn ChatSessionStore>> {
    Ok(open_backend_for_tenant(state, tenant, principal, audience)
        .await?
        .into_sessions())
}

/// The store that serves the request's history:
///
/// - over PostgreSQL, the content store of the request's tenant and member
///   (FSA12, `ah_local_db::history::PgContentStore`), every statement in a
///   transaction signed for them; on a multi-tenant server its coding
///   sessions are the ones the caller's team may see ([`TeamSessionGate`];
///   a request without a team context sees none);
/// - over a SQLite file, `history.sqlite` beside it (SDS3 cutover step 3,
///   `ah_local_db::history::open_history_backend`), migrated on its first
///   open, with the store of [`open_store_for_tenant`] as its sync state;
///   over an in-memory SQLite database, that store itself.
///
/// `principal` must already be attributed ([`attributed_principal`]).
pub(crate) async fn open_backend_for_tenant(
    state: &AppState,
    tenant: Option<&Extension<TenantContext>>,
    principal: Option<&DataPrincipal>,
    audience: &HistoryAudience,
) -> ServerResult<HistoryBackend> {
    if state.db.backend() != DatabaseBackend::Postgres {
        // While the session-index store is opening, which on the first start
        // after an upgrade includes the SDS3 migration, answer "not ready" at
        // once: this open would otherwise start or wait for that migration
        // inside the request. Once the store is open the process cache serves
        // this open. (PostgreSQL has no such migration.)
        // A missing master key is the history being unavailable, as when
        // this request's own open would fail for it, not "still opening".
        match crate::session_index::not_open(state).await {
            None => {}
            Some(crate::session_index::NotOpen::KeyUnavailable(reason)) => {
                return Err(ServerError::HistoryUnavailable(reason));
            }
            Some(crate::session_index::NotOpen::Opening) => {
                return Err(ServerError::ServiceUnavailable(
                    "the session index is still opening (the history migration may be \
                     running); try again shortly"
                        .to_string(),
                ));
            }
        }
        let store = open_store_for_tenant(state, tenant, principal).await?;
        return open_history_backend_with(store, state.config.history_index_features)
            .await
            .map_err(map_chat_history_err);
    }
    // No master key: on PostgreSQL the history is protected at rest by the
    // database's own encryption, and nothing in the content store is sealed
    // (Encrypted-Chat-History-Database.md, "Keys").
    let scope = request_history_scope(tenant, principal)?;
    let org_id = scope.org_id().to_string();
    let mut store =
        PgContentStore::new((*state.db).clone(), scope).map_err(map_chat_history_err)?;
    if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) {
        let gate: Arc<dyn CodingSessionGate> = match &audience.team {
            Some(team) => Arc::new(TeamSessionGate {
                sessions: state.session_store.clone(),
                org_id,
                team: team.team().map(|team| team.as_str().to_string()),
            }),
            None => Arc::new(NoCodingSessions),
        };
        store = store.with_coding_session_gate(gate);
    }
    Ok(HistoryBackend::Content(store))
}

/// Bring the coding sessions of the history up to date: index the recorded
/// sessions that have no entry before answering, and start the background
/// task that indexes the rest of the backlog, stale entries included
/// (`crate::session_index::catch_up_unlisted`,
/// `specs/Fleet-Session-Archive.md` §4 "When"). A stale entry is listed as
/// it is, so a history read costs its page, not the backlog.
///
/// This replaced a sync that looked at the first 100 sessions the store
/// listed, indexed only those never indexed, from the task prompt and at most
/// 64 events of user input and thoughts, and never refreshed one.
///
/// The sessions indexed are those of the request's tenant (FSA12), the
/// tenant of the store the request opened ([`HistoryScope::org_id`]): no
/// statement of a request spans two tenants. On a single-user server that is
/// tenant zero.
pub(crate) async fn index_recorded_sessions(state: &AppState, org_id: &str) -> ServerResult<()> {
    crate::session_index::catch_up_unlisted(state, org_id, crate::session_index::CATCH_UP_BUDGET)
        .await
        .map_err(Into::into)
}

fn item_from_decrypted(session: DecryptedChatSession) -> ChatHistorySessionItem {
    let session_kind = session.session_kind();
    let account_email = session.account_email().map(ToOwned::to_owned);
    let task_id = session.task_id().map(ToOwned::to_owned);
    let external_id = session
        .provider_conversation_id
        .clone()
        .unwrap_or_else(|| session.session_id.clone());
    let recording_path = session.payload.extra_metadata.get("ahr_path").cloned();
    let source_url = session.payload.provider_url.clone();
    let preview = session.summary.preview_snippet.clone();

    ChatHistorySessionItem {
        id: session.session_id.clone(),
        session_id: session.session_id,
        session_kind,
        provider: session.provider,
        profile_name: session.profile_name,
        account_email,
        external_id,
        provider_conversation_id: session.provider_conversation_id,
        task_id,
        origin: session.origin,
        title: session.summary.title,
        preview_snippet: preview.clone(),
        snippet: if preview.is_empty() {
            None
        } else {
            Some(preview)
        },
        matched_snippet: None,
        score: None,
        model: session.summary.model,
        turn_count: session.turn_count as usize,
        source_url,
        recording_path,
        encrypted_at_rest: true,
        created_at: session.created_at,
        updated_at: session.updated_at,
    }
}

fn detail_from_decrypted(session: DecryptedChatSession) -> ChatHistorySessionDetailResponse {
    let session_kind = session.session_kind();
    let account_email = session.account_email().map(ToOwned::to_owned);
    let task_id = session.task_id().map(ToOwned::to_owned);
    let external_id = session
        .provider_conversation_id
        .clone()
        .unwrap_or_else(|| session.session_id.clone());
    let recording_path = session.payload.extra_metadata.get("ahr_path").cloned();
    let source_url = session.payload.provider_url.clone();
    let turns = session
        .payload
        .turns
        .into_iter()
        .map(|t| ChatHistoryTurnDto {
            turn_index: t.turn_index,
            role: t.role,
            content: t.content,
            timestamp: t.created_at.clone(),
            created_at: t.created_at,
            model: t.model,
            citations: t.citations,
        })
        .collect();

    ChatHistorySessionDetailResponse {
        id: session.session_id.clone(),
        session_id: session.session_id,
        session_kind,
        provider: session.provider,
        profile_name: session.profile_name,
        account_email,
        external_id,
        provider_conversation_id: session.provider_conversation_id,
        task_id,
        origin: session.origin,
        title: session.summary.title,
        preview_snippet: session.summary.preview_snippet,
        model: session.summary.model,
        tags: session.summary.tags,
        extra_metadata: session.payload.extra_metadata,
        turn_count: session.turn_count as usize,
        uncompressed_bytes: session.uncompressed_bytes,
        compressed_bytes: session.compressed_bytes,
        created_at: session.created_at,
        updated_at: session.updated_at,
        source_url,
        recording_path,
        encrypted_at_rest: true,
        turns,
    }
}

// =============================================================================
// Route Handlers
// =============================================================================

/// `GET /api/v1/chat-history/status`
pub async fn get_status(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
) -> ServerResult<Json<ChatHistoryStatusResponse>> {
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(principal)| principal),
        &audience,
    );
    let store =
        open_session_store_for_tenant(&state, tenant.as_ref(), principal.as_ref(), &audience)
            .await?;
    let _ = index_recorded_sessions(&state, store.scope().org_id()).await;

    let all_sessions = store
        .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 1000)
        .await
        .map_err(map_chat_history_err)?;

    let mut chat_sessions = 0usize;
    let mut coding_sessions = 0usize;
    for session in &all_sessions {
        match session.session_kind() {
            SessionKind::Coding => coding_sessions += 1,
            SessionKind::Chat => chat_sessions += 1,
        }
    }

    let mut cursors = Vec::new();
    for provider in ["chatgpt", "claude", "gemini", "grok"] {
        let cursor = match store.sync_state() {
            Ok(sync) => sync.get_backfill_cursor(provider, "default").await,
            Err(error) => Err(error),
        };
        if let Ok(Some(cursor)) = cursor {
            cursors.push(cursor);
        }
    }

    Ok(Json(ChatHistoryStatusResponse {
        enabled: true,
        total_sessions: all_sessions.len(),
        chat_sessions,
        coding_sessions,
        cursors,
    }))
}

// =============================================================================
// SDS6: budgets, masking and audit of content reads
// =============================================================================

/// The sources the history endpoints serve (both, until SDS8 splits them).
fn history_sources() -> &'static [&'static str] {
    crate::data_auth::data_endpoint_sources(&axum::http::Method::GET, "/api/v1/chat-history")
        .unwrap_or(&[])
}

/// The organization whose audit chain a read is recorded in: the request's
/// tenant, which the data-auth layer sets to tenant zero on a single-user
/// daemon.
pub(crate) fn audit_org(tenant: Option<&Extension<TenantContext>>) -> String {
    tenant
        .map(|Extension(tenant)| tenant.org_id().as_str().to_string())
        .unwrap_or_else(|| TenantContext::default().org_id().as_str().to_string())
}

/// Whether a `content` parameter asks for the metadata-only (no-content) view
/// (SDS27). `metadata` and `titles` select it; absent, empty, `snippets` or
/// `full` keep the default content view.
fn wants_metadata_only(content: Option<&str>) -> ServerResult<bool> {
    match content.map(str::trim) {
        None | Some("") | Some("snippets") | Some("full") => Ok(false),
        Some("metadata") | Some("titles") => Ok(true),
        Some(other) => Err(ServerError::BadRequest(format!(
            "invalid value for parameter `content`: {other:?} (use `snippets` or `metadata`)"
        ))),
    }
}

/// Strip every content field from a list item, leaving only the structural
/// metadata a budget-exhausted UI may still show (ids, timestamps, counts,
/// provider and profile labels). SDS27: the metadata view carries no content —
/// no title, snippet, preview, source URL or account — so it can never leak a
/// secret and is charged nothing.
fn strip_content(item: &mut ChatHistorySessionItem) {
    item.title.clear();
    item.preview_snippet.clear();
    item.snippet = None;
    item.matched_snippet = None;
    item.source_url = None;
    item.account_email = None;
}

/// Mask the content fields of a list item: titles, snippets and the source
/// URL (a URL can carry a token in its query).
fn mask_item(item: &mut ChatHistorySessionItem, masked: &mut usize) {
    masking::mask_in_place(&mut item.title, masked);
    masking::mask_in_place(&mut item.preview_snippet, masked);
    masking::mask_option_in_place(&mut item.snippet, masked);
    masking::mask_option_in_place(&mut item.matched_snippet, masked);
    masking::mask_option_in_place(&mut item.source_url, masked);
}

/// Mask every content field of a transcript: the turns, their citations, the
/// title, the preview, the source URL, tags and metadata values.
fn mask_detail(detail: &mut ChatHistorySessionDetailResponse, masked: &mut usize) {
    masking::mask_in_place(&mut detail.title, masked);
    masking::mask_in_place(&mut detail.preview_snippet, masked);
    masking::mask_option_in_place(&mut detail.source_url, masked);
    for tag in &mut detail.tags {
        masking::mask_in_place(tag, masked);
    }
    for value in detail.extra_metadata.values_mut() {
        masking::mask_in_place(value, masked);
    }
    for turn in &mut detail.turns {
        masking::mask_in_place(&mut turn.content, masked);
        for citation in &mut turn.citations {
            masking::mask_option_in_place(&mut citation.url, masked);
            masking::mask_option_in_place(&mut citation.title, masked);
            masking::mask_option_in_place(&mut citation.cited_text, masked);
        }
    }
}

/// The serialized size of a response, which is what the bytes budget counts.
pub(crate) fn response_bytes(value: &impl Serialize) -> ServerResult<u64> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len() as u64)
        .map_err(|error| ServerError::Internal(format!("encoding the response: {error}")))
}

/// `GET /api/v1/chat-history/sessions?q=&kind=&provider=&not_provider=&account=&profile=&origin=&model=&after=&before=&has=&limit=`
///
/// Parameters are validated before the store is opened; an invalid value is
/// a 400 naming the parameter (see [`SessionsRequest::parse`]). Every result
/// is a snippet against the caller's read budget, masked unless the caller's
/// masking is lifted, and audited (`crate::data_access`).
pub async fn list_or_search_sessions(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
    Query(params): Query<ChatHistorySessionsParams>,
) -> ServerResult<Json<ChatHistorySessionsResponse>> {
    let request = SessionsRequest::parse(&params)?;
    let metadata_only = wants_metadata_only(params.content.as_deref())?;
    let search = params.q.as_deref().is_some_and(|q| !q.trim().is_empty());
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(principal)| principal),
        &audience,
    );
    let read = state
        .data_access
        .begin_read(
            &state.db,
            &audit_org(tenant.as_ref()),
            principal.as_ref(),
            ReadRequest {
                sources: history_sources(),
                // SDS27: the metadata-only view carries no content, so it is a
                // `Metadata` read that charges no content budget — the view a
                // UI shows when the content budget is spent.
                kind: if metadata_only {
                    ReadKind::Metadata
                } else {
                    ReadKind::List
                },
                resource: "chat-history/sessions",
                search,
            },
        )
        .await?;
    let store =
        open_session_store_for_tenant(&state, tenant.as_ref(), principal.as_ref(), &audience)
            .await?;
    if request.may_include_coding() {
        let _ = index_recorded_sessions(&state, store.scope().org_id()).await;
    }
    let mut response = sessions_response(store.as_ref(), &request).await?;
    // A deleted session is in no channel; its entry is removed by the
    // deletion, and one a failed removal left behind is not served.
    let listed = response.items.len();
    response
        .items
        .retain(|item| !crate::session_deletion::deleted_on(&state, &item.session_id));
    response
        .sessions
        .retain(|item| !crate::session_deletion::deleted_on(&state, &item.session_id));
    response.total = response.total.saturating_sub(listed - response.items.len());
    let mut masked = 0usize;
    if metadata_only {
        // No content leaves the daemon in this view, so there is nothing to
        // mask and nothing to charge against the content budget.
        for item in response.items.iter_mut() {
            strip_content(item);
        }
        for item in response.sessions.iter_mut() {
            strip_content(item);
        }
    } else if read.masks() {
        for item in response.items.iter_mut() {
            mask_item(item, &mut masked);
        }
        // `sessions` repeats `items` for older clients; mask it the same way
        // but count each secret once.
        let mut repeated = 0usize;
        for item in response.sessions.iter_mut() {
            mask_item(item, &mut repeated);
        }
    }
    let items: Vec<String> = response.items.iter().map(|item| item.session_id.clone()).collect();
    let charge = if metadata_only {
        Charge::default()
    } else {
        Charge {
            sessions: 0,
            snippets: items.len() as u64,
            bytes: response_bytes(&response)?,
        }
    };
    read.commit(charge, items, masked).await?;
    Ok(Json(response))
}

/// `GET /api/v1/chat-history/sessions/:id`
///
/// One transcript against the caller's read budget, masked unless the
/// caller's masking is lifted, and audited (`crate::data_access`).
pub async fn get_session_detail(
    State(state): State<AppState>,
    principal: Option<Extension<DataPrincipal>>,
    tenant: Option<Extension<TenantContext>>,
    caller: Option<Extension<AuthenticatedTenantPrincipal>>,
    team: Option<Extension<TeamContext>>,
    Path(id): Path<String>,
) -> ServerResult<Json<ChatHistorySessionDetailResponse>> {
    let resource = format!("chat-history/sessions/{id}");
    let audience = HistoryAudience::of(caller, team);
    let principal = attributed_principal(
        &state,
        tenant.as_ref(),
        principal.as_ref().map(|Extension(principal)| principal),
        &audience,
    );
    let read = state
        .data_access
        .begin_read(
            &state.db,
            &audit_org(tenant.as_ref()),
            principal.as_ref(),
            ReadRequest {
                sources: history_sources(),
                kind: ReadKind::Transcript,
                resource: &resource,
                search: false,
            },
        )
        .await?;
    let mut detail =
        find_session_detail(&state, tenant.as_ref(), principal.as_ref(), &audience, &id).await?;
    let mut masked = 0usize;
    if read.masks() {
        mask_detail(&mut detail, &mut masked);
    }
    let charge = Charge {
        sessions: 1,
        snippets: 0,
        bytes: response_bytes(&detail)?,
    };
    read.commit(charge, vec![detail.session_id.clone()], masked).await?;
    Ok(Json(detail))
}

/// The transcript `id` names: a session id, else a task id or a provider
/// conversation id.
async fn find_session_detail(
    state: &AppState,
    tenant: Option<&Extension<TenantContext>>,
    principal: Option<&DataPrincipal>,
    audience: &HistoryAudience,
    id: &str,
) -> ServerResult<ChatHistorySessionDetailResponse> {
    let store = open_session_store_for_tenant(state, tenant, principal, audience).await?;
    let _ = index_recorded_sessions(state, store.scope().org_id()).await;
    if crate::session_deletion::deleted_on(state, id) {
        return Err(ServerError::SessionNotFound(id.to_string()));
    }

    if let Some(session) = store.get_session(id).await.map_err(map_chat_history_err)? {
        return Ok(detail_from_decrypted(session));
    }

    // Fallback: check if `id` matches a `task_id` or `provider_conversation_id`
    let candidates = store
        .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 500)
        .await
        .map_err(map_chat_history_err)?;
    if let Some(matched) = candidates
        .into_iter()
        .find(|s| s.task_id() == Some(id) || s.provider_conversation_id.as_deref() == Some(id))
    {
        return Ok(detail_from_decrypted(matched));
    }

    Err(ServerError::SessionNotFound(id.to_string()))
}

#[cfg(test)]
mod tests {
    //! Mock justification: `FailingKeys` and `FixedKeys` stand in for the
    //! production key loader, whose failure modes (a locked Keychain, an
    //! absent Secret Service) cannot be produced on demand on a test host; the
    //! loader itself is tested against real files and the `keyring_core` mock
    //! in `ah_local_db::chat_history_keys`. `MockServerDependencies` supplies
    //! the rest of `AppState` (task manager, sandbox backends) that the
    //! history handlers never touch; the history store under test is the real
    //! one on a real SQLite database.
    use super::*;
    use ah_local_db::{
        ChatAeadCipher, ChatConversationPayload, ChatHistoryKeySource, ChatHistoryResult,
        ChatSearchQuery, ChatSessionAccount, ChatSurface, ChatTurn, CodingSessionIndexInput,
        Database, SymmetricKey, UpsertChatSessionRequest,
    };

    /// The account of the invented ChatGPT sessions (HBR8,
    /// `specs/Chat-History-Sync-State.md` §4.1): an invented `user.id`.
    fn invented_account() -> Option<ChatSessionAccount> {
        Some(ChatSessionAccount {
            account_key: "id:user-Ex4mpleAcc0untId00000001".to_string(),
            label: None,
        })
    }
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A key source that fails, counting its calls. Mock justification: the
    /// production loader's failure modes (locked Keychain, absent Secret
    /// Service) cannot be produced on demand on a test host; what is under
    /// test here is the handler's reaction to *any* loader failure, and the
    /// loader itself is tested against real files and the keyring mock in
    /// `ah_local_db::chat_history_keys`.
    #[derive(Debug, Default)]
    struct FailingKeys {
        calls: AtomicUsize,
    }

    impl ChatHistoryKeySource for FailingKeys {
        fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ChatHistoryError::KeyUnavailable(
                "the macOS login Keychain is unavailable: locked".to_string(),
            ))
        }
    }

    /// A key source holding a fixed key (the positive control).
    #[derive(Debug)]
    struct FixedKeys;

    impl ChatHistoryKeySource for FixedKeys {
        fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
            Ok(SymmetricKey::from_bytes([0x17; 32]))
        }
    }

    async fn state_with_keys(keys: Arc<dyn ChatHistoryKeySource>) -> AppState {
        let config = crate::ServerConfig {
            deployment_mode: crate::DeploymentMode::SingleUser,
            ..crate::ServerConfig::default()
        };
        let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        state.chat_history_keys = keys;
        state
    }

    fn router(state: AppState) -> axum::Router {
        axum::Router::new()
            .route(
                "/api/v1/chat-history/status",
                axum::routing::get(get_status),
            )
            .route(
                "/api/v1/chat-history/sessions",
                axum::routing::get(list_or_search_sessions),
            )
            .route(
                "/api/v1/chat-history/sessions/:id",
                axum::routing::get(get_session_detail),
            )
            .route(
                "/api/v1/chat-history/facets",
                axum::routing::get(get_facets),
            )
            // The data-auth layer is not under test here; it is the signed-in
            // UI principal it would insert (`tests/data_endpoint_auth.rs`
            // tests that layer).
            .layer(axum::Extension(DataPrincipal::HumanUi {
                credential: crate::data_auth::UiCredentialId::from_digest([7; 32]),
            }))
            .with_state(state)
    }

    async fn get(router: &axum::Router, uri: &str) -> (axum::http::StatusCode, serde_json::Value) {
        use tower::ServiceExt as _;
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("body");
        let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    /// Whether the history store was ever opened on the state's database. The
    /// migrations create the session index's tables
    /// (`20261028000100_chat_history_session_index`) and the sync-state
    /// tables (`20261117000100_chat_history_sync_state_tenancy`), so their
    /// presence says nothing; an open creates the store's salt and the tables
    /// only the store creates on SQLite (`history_conversations`, of
    /// `ah_local_db::history::HISTORY_SCHEMA_STATEMENTS`).
    async fn history_tables_exist(state: &AppState) -> bool {
        let salt = sqlx::query("SELECT key FROM chat_history_meta WHERE key = 'db_salt'")
            .fetch_optional(state.db.pool())
            .await
            .expect("query chat_history_meta")
            .is_some();
        let opened = sqlx::query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'history_conversations'",
        )
        .fetch_optional(state.db.pool())
        .await
        .expect("query sqlite_master")
        .is_some();
        salt || opened
    }

    /// FSA12 (`specs/Encrypted-Chat-History-Database.md`, "Tenant-scoped
    /// history", "The model"): the scope comes from the credential. Every
    /// principal of a single-user server is tenant zero's one member; a
    /// multi-tenant REST credential is its organization's authenticated user,
    /// and one that names no user has no personal history.
    #[test]
    fn history_scope_follows_the_request_credential() {
        let ui = DataPrincipal::HumanUi {
            credential: crate::data_auth::UiCredentialId::from_digest([7; 32]),
        };
        assert_eq!(
            request_history_scope(None, Some(&ui)).expect("single-user"),
            HistoryScope::single_user()
        );
        assert_eq!(
            request_history_scope(Some(&Extension(TenantContext::default())), None)
                .expect("single-user"),
            HistoryScope::single_user()
        );
        let org = "11111111-1111-4111-8111-111111111111";
        let tenant = Extension(TenantContext::new(
            ah_local_db::TenantId::new(org).expect("tenant id"),
        ));
        let member = DataPrincipal::TenantRestCredential {
            org_id: org.to_string(),
            user_id: Some("user-invented-member".to_string()),
        };
        let scope = request_history_scope(Some(&tenant), Some(&member)).expect("member");
        assert_eq!(scope.org_id(), org);
        assert_eq!(scope.owner_user_id(), "user-invented-member");
        let sdk = DataPrincipal::TenantRestCredential {
            org_id: org.to_string(),
            user_id: None,
        };
        assert!(matches!(
            request_history_scope(Some(&tenant), Some(&sdk)),
            Err(ServerError::Forbidden(_))
        ));
    }

    /// FSA12: on a single-user server over SQLite, a request whose tenant is
    /// not tenant zero is refused `403`, before any history is served; tenant
    /// zero's request opens the store as before.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_sqlite_history_refuses_a_request_of_another_tenant() {
        let state = state_with_keys(Arc::new(FixedKeys)).await;
        let other = Extension(TenantContext::new(
            ah_local_db::TenantId::new("11111111-1111-4111-8111-111111111111").expect("tenant id"),
        ));
        let refused = open_store_for_tenant(&state, Some(&other), None)
            .await
            .err()
            .expect("another tenant is refused over SQLite");
        assert!(matches!(refused, ServerError::Forbidden(_)), "{refused:?}");
        let store = open_store_for_tenant(&state, None, None)
            .await
            .expect("tenant zero's one member opens the store");
        assert!(store.scope().is_single_user());
    }

    /// SDS1 verification: when the key loader fails, every history endpoint
    /// answers `503 history-unavailable` with the reason, and the store is
    /// never opened (so nothing is ever sealed under a constant key).
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_chat_history_handler_refuses_without_key() {
        let keys = Arc::new(FailingKeys::default());
        let state = state_with_keys(keys.clone()).await;
        let app = router(state.clone());
        // The HSF2 endpoints (structured sessions filters and facets) take the
        // same key path as the others.
        let uris = [
            "/api/v1/chat-history/status",
            "/api/v1/chat-history/sessions?kind=all",
            "/api/v1/chat-history/sessions?q=zstd",
            "/api/v1/chat-history/sessions?provider=claude&origin=human&has=citations",
            "/api/v1/chat-history/sessions/chat-1",
            "/api/v1/chat-history/facets",
        ];
        for uri in uris {
            let (status, body) = get(&app, uri).await;
            assert_eq!(
                status,
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "{uri}: {body}"
            );
            assert_eq!(
                body["type"].as_str(),
                Some("https://docs.example.com/errors/history-unavailable"),
                "{uri}: {body}"
            );
            assert!(
                body["detail"].as_str().is_some_and(|d| d.contains("Keychain is unavailable")),
                "{uri}: the reason is reported: {body}"
            );
        }
        assert_eq!(
            keys.calls.load(Ordering::SeqCst),
            uris.len(),
            "every request asks the loader"
        );
        assert!(
            !history_tables_exist(&state).await,
            "the store must never be opened without the real key"
        );

        // Positive control: the same requests succeed once a key is available.
        let state = state_with_keys(Arc::new(FixedKeys)).await;
        let (status, body) = get(&router(state.clone()), "/api/v1/chat-history/status").await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        let (status, body) = get(&router(state.clone()), "/api/v1/chat-history/facets").await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(history_tables_exist(&state).await);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn unconfigured_servers_report_history_unavailable() {
        let state = state_with_keys(crate::state::unconfigured_chat_history_keys()).await;
        let (status, body) = get(&router(state), "/api/v1/chat-history/sessions").await;
        assert_eq!(
            status,
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "{body}"
        );
    }

    /// SDS6 masking covers the source URL as well as the text: a provider
    /// link can carry a token in its query string. The token is an invented
    /// fixture.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn masking_covers_the_source_url_of_items_and_transcripts() {
        const URL_TOKEN: &str = "ghp_Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2";
        let db = Database::open_in_memory().await.expect("in-memory DB");
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([0x3C; 32]),
        )
        .await
        .expect("open store");
        store
            .upsert_session(&UpsertChatSessionRequest {
                session_id: "chat-url-token".to_string(),
                provider: "chatgpt".to_string(),
                profile_name: "invented-profile".to_string(),
                provider_conversation_id: Some("c-url".to_string()),
                origin: ChatOrigin::Human {
                    surface: ChatSurface::Backfill,
                },
                cipher: ChatAeadCipher::Aes256Gcm,
                source: None,
                account: invented_account(),
                created_at: "2026-10-21T01:00:00Z".to_string(),
                updated_at: "2026-10-21T01:00:05Z".to_string(),
                payload: ChatConversationPayload {
                    title: "A shared link".to_string(),
                    provider_url: Some(format!(
                        "https://chat.example.invalid/c/c-url?access_token={URL_TOKEN}"
                    )),
                    model: None,
                    turns: vec![ChatTurn {
                        turn_index: 0,
                        role: ChatRole::User,
                        content: "nothing secret here".to_string(),
                        created_at: None,
                        model: None,
                        citations: Vec::new(),
                    }],
                    extra_metadata: BTreeMap::new(),
                },
            })
            .await
            .expect("upsert");
        let session = store.get_session("chat-url-token").await.expect("get").expect("present");

        let mut item = item_from_decrypted(session.clone());
        let mut masked = 0;
        mask_item(&mut item, &mut masked);
        let url = item.source_url.as_deref().expect("url kept");
        assert!(!url.contains(URL_TOKEN), "{url}");
        assert!(url.starts_with("https://chat.example.invalid/c/c-url?access_token="));
        assert_eq!(masked, 1);

        let mut detail = detail_from_decrypted(session);
        let mut masked = 0;
        mask_detail(&mut detail, &mut masked);
        let url = detail.source_url.as_deref().expect("url kept");
        assert!(!url.contains(URL_TOKEN), "{url}");
        assert_eq!(masked, 1);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_chat_history_rest_list_search_and_detail() {
        let db = Database::open_in_memory().await.expect("in-memory DB");
        let master_key = SymmetricKey::from_bytes([0x5A; 32]);
        let store = EncryptedChatHistoryStore::open_with_master_key(db.pool().clone(), master_key)
            .await
            .expect("open store");

        let mut extra_metadata = BTreeMap::new();
        extra_metadata.insert(
            "account_email".to_string(),
            "alice@metacraft.labs".to_string(),
        );

        // 1. Insert a backfilled human ChatGPT conversation with account_email
        store
            .upsert_session(&UpsertChatSessionRequest {
                session_id: "chat-gpt-101".to_string(),
                provider: "chatgpt".to_string(),
                profile_name: "work-profile".to_string(),
                provider_conversation_id: Some("c-101".to_string()),
                origin: ChatOrigin::Human {
                    surface: ChatSurface::Backfill,
                },
                cipher: ChatAeadCipher::Aes256Gcm,
                source: None,
                account: invented_account(),
                created_at: "2026-10-16T01:00:00Z".to_string(),
                updated_at: "2026-10-16T01:00:05Z".to_string(),
                payload: ChatConversationPayload {
                    title: "Designing Zero-Knowledge Blind Index in Rust".to_string(),
                    provider_url: Some("https://chatgpt.com/c/c-101".to_string()),
                    model: Some("gpt-5".to_string()),
                    turns: vec![
                        ChatTurn {
                            turn_index: 0,
                            role: ChatRole::User,
                            content: "How do we combine zstd compression with AES-256-GCM?"
                                .to_string(),
                            created_at: Some("2026-10-16T01:00:00Z".to_string()),
                            model: None,
                            citations: Vec::new(),
                        },
                        ChatTurn {
                            turn_index: 1,
                            role: ChatRole::Assistant,
                            content:
                                "Always compress plaintext before AEAD encryption and bind metadata in AAD."
                                    .to_string(),
                            created_at: Some("2026-10-16T01:00:05Z".to_string()),
                            model: Some("gpt-5".to_string()),
                            citations: Vec::new(),
                        },
                    ],
                    extra_metadata,
                },
            })
            .await
            .expect("upsert chat session");

        // 2. Index a coding session
        store
            .index_coding_session(&CodingSessionIndexInput {
                session_id: "coding-ses-202".to_string(),
                task_id: Some("task-202".to_string()),
                agent_name: "claude-code".to_string(),
                model: Some("claude-opus-4-6".to_string()),
                title: "Implement AHRE v1 encryption for .ahr recordings".to_string(),
                working_dir: Some("/workspace/agent-harbor".to_string()),
                ahr_path: Some("/tmp/recordings/coding-ses-202/events.ahr".to_string()),
                created_at: "2026-10-16T02:00:00Z".to_string(),
                updated_at: "2026-10-16T02:01:00Z".to_string(),
                turns: vec![ChatTurn {
                    turn_index: 0,
                    role: ChatRole::User,
                    content: "Encrypt Brotli AHRC blocks with K_ahr_dek at rest.".to_string(),
                    created_at: Some("2026-10-16T02:00:00Z".to_string()),
                    model: None,
                    citations: Vec::new(),
                }],
            })
            .await
            .expect("index coding session");

        // Verify filter by All, Coding, Chat
        let all = store
            .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 50)
            .await
            .expect("list all");
        assert_eq!(all.len(), 2);

        let only_chat = store
            .list_sessions(
                SessionKindFilter::Chat,
                ChatOriginFilter::HumanOnly,
                None,
                50,
            )
            .await
            .expect("list chat");
        assert_eq!(only_chat.len(), 1);
        let chat_dto = detail_from_decrypted(only_chat.into_iter().next().unwrap());
        assert_eq!(chat_dto.session_kind, SessionKind::Chat);
        assert_eq!(
            chat_dto.account_email.as_deref(),
            Some("alice@metacraft.labs")
        );
        assert_eq!(chat_dto.turns.len(), 2);

        let only_coding = store
            .list_sessions(SessionKindFilter::Coding, ChatOriginFilter::All, None, 50)
            .await
            .expect("list coding");
        assert_eq!(only_coding.len(), 1);
        let coding_item = item_from_decrypted(only_coding.into_iter().next().unwrap());
        assert_eq!(coding_item.session_kind, SessionKind::Coding);
        assert_eq!(coding_item.task_id.as_deref(), Some("task-202"));

        // Verify unified keyword search
        let hits = store
            .search_unified(
                &ChatSearchQuery {
                    query: "AHRE".to_string(),
                    origin_filter: ChatOriginFilter::All,
                    provider: None,
                    profile_name: None,
                    limit: 10,
                },
                SessionKindFilter::Coding,
            )
            .await
            .expect("search unified coding");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "coding-ses-202");
    }

    /// The tenant's entry row of `session_id`: its `index_source_seq`, or
    /// `None` without an entry.
    async fn entry_source_seq(state: &AppState, session_id: &str) -> Option<Option<i64>> {
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT index_source_seq FROM chat_sessions WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_optional(state.db.pool())
        .await
        .expect("entry row")
    }

    /// The session list costs what its page costs, not what the index
    /// backlog costs (issue
    /// `2026-11-14-the-chat-history-list-rebuilds-stale-index-entries-before-it-answers`).
    ///
    /// A session with no entry is invisible to the list, so it is indexed
    /// before the answer. A session whose entry is only older than its
    /// recording (every live session, on a server whose appends fail to
    /// index) is already listed; rebuilding it before the answer made the
    /// fleet hub's list wait 79 s for nine rebuilds. The test holds the
    /// server's one rebuild turn (`SessionIndexService::rebuild_turn`), as
    /// a finalize or a background rebuild holds it, and requires the list to
    /// answer meanwhile: a list that rebuilds the stale entry waits for the
    /// turn and never answers. The timeout only detects that wait; it is
    /// not a latency bound. Once the turn is released the background
    /// catch-up the list started brings the entry up to date.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_session_list_does_not_wait_for_stale_entry_rebuilds() {
        let state = state_with_keys(Arc::new(FixedKeys)).await;
        let app = router(state.clone());
        let session_id = "6f1c2b9e-0000-4000-8000-00000000c0de";
        sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, 'running', ?)")
            .bind(session_id)
            .bind("2026-11-14T09:00:00Z")
            .execute(state.db.pool())
            .await
            .expect("session row");

        // Without an entry the session is not listed: the list indexes it
        // before it answers.
        let (status, body) = get(&app, "/api/v1/chat-history/sessions?kind=coding").await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        let listed = |body: &serde_json::Value| {
            body["items"]
                .as_array()
                .expect("items")
                .iter()
                .any(|item| item["sessionId"] == session_id)
        };
        assert!(
            listed(&body),
            "an unindexed session is indexed first: {body}"
        );
        assert_eq!(entry_source_seq(&state, session_id).await, Some(Some(0)));

        // The recording moves past the entry: the entry is stale.
        sqlx::query(
            "INSERT INTO recordings_index (session_id, events_ahr_path, acknowledged_seq) \
             VALUES (?, 'events.ahr', 7)",
        )
        .bind(session_id)
        .execute(state.db.pool())
        .await
        .expect("recording row");

        let turn = state.session_index.rebuild_turn().await.expect("rebuild turn");
        let answered = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            get(&app, "/api/v1/chat-history/sessions?kind=coding&limit=1"),
        )
        .await;
        let (status, body) =
            answered.expect("the list waited for a rebuild of an entry it already lists");
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        assert!(listed(&body), "the stale entry is listed as it is: {body}");
        assert_eq!(
            entry_source_seq(&state, session_id).await,
            Some(Some(0)),
            "nothing rebuilt the entry while the turn was held"
        );

        // The background catch-up the list started rebuilds it once it gets
        // the turn.
        drop(turn);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        while entry_source_seq(&state, session_id).await != Some(Some(7)) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the background catch-up never rebuilt the stale entry"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}
