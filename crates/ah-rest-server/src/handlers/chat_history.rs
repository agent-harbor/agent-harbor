// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified Encrypted Session & Chat History REST API endpoints.
//!
//! Exposes the local/daemon [`EncryptedChatHistoryStore`] over REST so the
//! WebUI, Slint UI, TUI, and CLI can browse and search both **coding sessions**
//! (`session_kind = "coding"`) and **chat sessions** (`session_kind = "chat"`)
//! through a single encrypted store and HMAC-SHA-256 blind index + BM25 ranker
//! (see `specs/Encrypted-Chat-History-Database.md` §7).
//!
//! # Endpoints
//!
//! - `GET /api/v1/chat-history/status` — Summary counts and backfill cursors.
//! - `GET /api/v1/chat-history/sessions?kind=all|coding|chat&q=<keywords>&provider=<p>&limit=100` —
//!   List or keyword-search unified coding and chat sessions.
//! - `GET /api/v1/chat-history/sessions/:id` — Fetch decrypted conversation turns
//!   and metadata for a single session.

use std::collections::BTreeMap;

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use ah_local_db::{
    BackfillCursor, ChatCitation, ChatHistoryError, ChatOrigin, ChatOriginFilter, ChatRole,
    ChatSearchQuery, ChatTurn, CodingSessionIndexInput, DecryptedChatSession,
    EncryptedChatHistoryStore, SessionKind, SessionKindFilter,
};
use ah_rest_api_contract::{FilterQuery, SessionEvent};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use tracing::warn;

// =============================================================================
// Request / Response DTOs
// =============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListChatHistorySessionsQuery {
    /// Session kind filter: `"all"` (or `"both"`), `"coding"`, or `"chat"`.
    pub kind: Option<String>,
    /// Optional keyword search query evaluated against the HMAC-SHA-256 blind
    /// index and post-decryption BM25 ranker.
    pub q: Option<String>,
    /// Optional provider filter (`"chatgpt"`, `"claude"`, `"gemini"`, `"grok"`, `"coding"`, etc.).
    pub provider: Option<String>,
    /// Optional origin filter (`"human"`, `"agent_ask"`, or `"all"`).
    pub origin: Option<String>,
    /// Maximum number of results to return (default: 100, max: 500).
    pub limit: Option<usize>,
}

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

fn map_chat_history_err(err: ChatHistoryError) -> ServerError {
    match err {
        ChatHistoryError::KeyUnavailable(reason) => ServerError::HistoryUnavailable(reason),
        other => ServerError::Internal(format!("Encrypted chat history error: {other}")),
    }
}

/// Open the history store under the master key from `state.chat_history_keys`.
///
/// There is no fallback key: when the key cannot be loaded every history
/// endpoint answers `503 history-unavailable` with the reason
/// (`specs/Encrypted-Chat-History-Database.md` § Known Defects item 2, fixed
/// by SDS1). Content sealed under a constant key would be plaintext in all
/// but name.
async fn open_store_for_state(state: &AppState) -> ServerResult<EncryptedChatHistoryStore> {
    let pool = state.db.pool().clone();
    EncryptedChatHistoryStore::open_with_key_source(pool, state.chat_history_keys.clone())
        .await
        .map_err(|err| {
            if let ChatHistoryError::KeyUnavailable(reason) = &err {
                warn!(reason = %reason, "chat history is unavailable: no master key");
            }
            map_chat_history_err(err)
        })
}

fn parse_kind_filter(raw: Option<&str>) -> (SessionKindFilter, String) {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("coding") | Some("code") | Some("tasks") => {
            (SessionKindFilter::Coding, "coding".to_string())
        }
        Some("chat") | Some("chats") | Some("conversations") => {
            (SessionKindFilter::Chat, "chat".to_string())
        }
        _ => (SessionKindFilter::All, "all".to_string()),
    }
}

fn parse_origin_filter(raw: Option<&str>, kind_filter: SessionKindFilter) -> ChatOriginFilter {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("human") | Some("human_only") => ChatOriginFilter::HumanOnly,
        Some("agent_ask") | Some("agent_ask_only") => ChatOriginFilter::AgentAskOnly,
        Some("all") => ChatOriginFilter::All,
        _ => match kind_filter {
            SessionKindFilter::Chat => ChatOriginFilter::HumanOnly,
            SessionKindFilter::All | SessionKindFilter::Coding => ChatOriginFilter::All,
        },
    }
}

/// Synchronize active/recent coding sessions from `state.session_store` into
/// the unified [`EncryptedChatHistoryStore`] so that coding tasks created via
/// REST/CLI are immediately searchable alongside chat sessions.
async fn sync_live_coding_sessions(
    state: &AppState,
    store: &EncryptedChatHistoryStore,
) -> ServerResult<()> {
    let Ok(live_sessions) = state.session_store.list_sessions(&FilterQuery::default()).await else {
        return Ok(());
    };

    for session in live_sessions.into_iter().take(100) {
        if let Ok(Some(_existing)) = store.get_session(&session.id).await {
            continue;
        }
        let events = state.session_store.get_session_events(&session.id).await.unwrap_or_default();
        let mut turns = Vec::new();
        if !session.task.prompt.trim().is_empty() {
            turns.push(ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: session.task.prompt.clone(),
                created_at: Some(session.created_at.to_rfc3339()),
                model: None,
                citations: Vec::new(),
            });
        }
        for event in events.iter().take(64) {
            match event {
                SessionEvent::Thought(thought) => {
                    let text = String::from_utf8_lossy(&thought.thought);
                    if !text.trim().is_empty() {
                        turns.push(ChatTurn {
                            turn_index: turns.len() as u32,
                            role: ChatRole::Assistant,
                            content: text.into_owned(),
                            created_at: Some(thought.timestamp.to_string()),
                            model: None,
                            citations: Vec::new(),
                        });
                    }
                }
                SessionEvent::UserInput(input) => {
                    let text = String::from_utf8_lossy(&input.content);
                    if !text.trim().is_empty() {
                        turns.push(ChatTurn {
                            turn_index: turns.len() as u32,
                            role: ChatRole::User,
                            content: text.into_owned(),
                            created_at: Some(input.timestamp.to_string()),
                            model: None,
                            citations: Vec::new(),
                        });
                    }
                }
                _ => {}
            }
        }
        if turns.is_empty() {
            turns.push(ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: session.task.prompt.clone(),
                created_at: Some(session.created_at.to_rfc3339()),
                model: None,
                citations: Vec::new(),
            });
        }

        let title = session
            .task
            .prompt
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("Coding Session")
            .to_string();

        let _ = store
            .index_coding_session(&CodingSessionIndexInput {
                session_id: session.id.clone(),
                task_id: Some(session.id.clone()),
                agent_name: session.agent.agent.software.to_string(),
                model: None,
                title,
                working_dir: None,
                ahr_path: None,
                created_at: session.created_at.to_rfc3339(),
                updated_at: session.updated_at.to_rfc3339(),
                turns,
            })
            .await;
    }

    Ok(())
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
) -> ServerResult<Json<ChatHistoryStatusResponse>> {
    let store = open_store_for_state(&state).await?;
    let _ = sync_live_coding_sessions(&state, &store).await;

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
        if let Ok(Some(cursor)) = store.get_backfill_cursor(provider, "default").await {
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

/// `GET /api/v1/chat-history/sessions?kind=all|coding|chat&q=<keywords>&provider=<p>&limit=100`
pub async fn list_or_search_sessions(
    State(state): State<AppState>,
    Query(query): Query<ListChatHistorySessionsQuery>,
) -> ServerResult<Json<ChatHistorySessionsResponse>> {
    let store = open_store_for_state(&state).await?;
    let (kind_filter, kind_label) = parse_kind_filter(query.kind.as_deref());
    let origin_filter = parse_origin_filter(query.origin.as_deref(), kind_filter);
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let provider_filter = query.provider.as_deref().map(str::trim).filter(|s| !s.is_empty());

    if kind_filter.matches(SessionKind::Coding) {
        let _ = sync_live_coding_sessions(&state, &store).await;
    }

    let trimmed_q = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty());

    let sessions = if let Some(q_str) = trimmed_q {
        let search_query = ChatSearchQuery {
            query: q_str.to_string(),
            origin_filter,
            provider: provider_filter.map(ToOwned::to_owned),
            profile_name: None,
            limit,
        };
        let hits = store
            .search_unified(&search_query, kind_filter)
            .await
            .map_err(map_chat_history_err)?;

        let mut items = Vec::with_capacity(hits.len());
        for hit in hits {
            if let Ok(Some(full)) = store.get_session(&hit.session_id).await {
                let mut item = item_from_decrypted(full);
                item.snippet = Some(hit.snippet.clone());
                item.matched_snippet = Some(hit.snippet.clone());
                item.preview_snippet = hit.snippet;
                item.score = Some(hit.bm25_score);
                items.push(item);
            } else {
                let external_id =
                    hit.provider_conversation_id.clone().unwrap_or_else(|| hit.session_id.clone());
                items.push(ChatHistorySessionItem {
                    id: hit.session_id.clone(),
                    session_id: hit.session_id,
                    session_kind: SessionKind::Chat,
                    provider: hit.provider,
                    profile_name: hit.profile_name,
                    account_email: None,
                    external_id,
                    provider_conversation_id: hit.provider_conversation_id,
                    task_id: None,
                    origin: hit.origin,
                    title: hit.title,
                    preview_snippet: hit.snippet.clone(),
                    snippet: Some(hit.snippet.clone()),
                    matched_snippet: Some(hit.snippet),
                    score: Some(hit.bm25_score),
                    model: None,
                    turn_count: 0,
                    source_url: None,
                    recording_path: None,
                    encrypted_at_rest: true,
                    created_at: hit.updated_at.clone(),
                    updated_at: hit.updated_at,
                });
            }
        }
        items
    } else {
        let listed = store
            .list_sessions(kind_filter, origin_filter, provider_filter, limit)
            .await
            .map_err(map_chat_history_err)?;
        listed.into_iter().map(item_from_decrypted).collect()
    };

    let total = sessions.len();
    Ok(Json(ChatHistorySessionsResponse {
        items: sessions.clone(),
        sessions,
        total,
        kind: kind_label,
        query: trimmed_q.map(ToOwned::to_owned),
    }))
}

/// `GET /api/v1/chat-history/sessions/:id`
pub async fn get_session_detail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<ChatHistorySessionDetailResponse>> {
    let store = open_store_for_state(&state).await?;
    let _ = sync_live_coding_sessions(&state, &store).await;

    if let Some(session) = store.get_session(&id).await.map_err(map_chat_history_err)? {
        return Ok(Json(detail_from_decrypted(session)));
    }

    // Fallback: check if `id` matches a `task_id` or `provider_conversation_id`
    let candidates = store
        .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 500)
        .await
        .map_err(map_chat_history_err)?;
    if let Some(matched) = candidates.into_iter().find(|s| {
        s.task_id() == Some(id.as_str())
            || s.provider_conversation_id.as_deref() == Some(id.as_str())
    }) {
        return Ok(Json(detail_from_decrypted(matched)));
    }

    Err(ServerError::SessionNotFound(id))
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
        ChatSurface, Database, SymmetricKey, UpsertChatSessionRequest,
    };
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

    async fn history_tables_exist(state: &AppState) -> bool {
        sqlx::query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'chat_history_meta'",
        )
        .fetch_optional(state.db.pool())
        .await
        .expect("query sqlite_master")
        .is_some()
    }

    /// SDS1 verification: when the key loader fails, every history endpoint
    /// answers `503 history-unavailable` with the reason, and the store is
    /// never opened (so nothing is ever sealed under a constant key).
    #[tokio::test]
    async fn test_chat_history_handler_refuses_without_key() {
        let keys = Arc::new(FailingKeys::default());
        let state = state_with_keys(keys.clone()).await;
        let app = router(state.clone());
        for uri in [
            "/api/v1/chat-history/status",
            "/api/v1/chat-history/sessions?kind=all",
            "/api/v1/chat-history/sessions?q=zstd",
            "/api/v1/chat-history/sessions/chat-1",
        ] {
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
            4,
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
        assert!(history_tables_exist(&state).await);
    }

    #[tokio::test]
    async fn unconfigured_servers_report_history_unavailable() {
        let state = state_with_keys(crate::state::unconfigured_chat_history_keys()).await;
        let (status, body) = get(&router(state), "/api/v1/chat-history/sessions").await;
        assert_eq!(
            status,
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "{body}"
        );
    }

    #[tokio::test]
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
}
