// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 Slice 2: agent-facing chat tools exposed as REST endpoints.
//!
//! These endpoints surface the four tools the manager agent invokes
//! when handling a group inbound:
//!
//! - `POST /api/v1/chat/tools/search-messages` — full-text search over
//!   the running tenant's `channel_messages` rows (substring match,
//!   ordered by timestamp).
//! - `POST /api/v1/chat/tools/get-user` — fetch one user's record from
//!   the network adapter (Telegram: `getChatMember`).
//! - `POST /api/v1/chat/tools/list-room-members` — list the chat
//!   administrators (Telegram: `getChatAdministrators`) enriched with
//!   AH-binding status (bound to which tenant / unbound).
//! - `POST /api/v1/chat/tools/recent-history` — last `n` messages
//!   from the running tenant's `channel_messages` for a room.
//!
//! All endpoints are tenant-scoped via [`TenantContext`].  The
//! search / recent-history endpoints REFUSE to surface messages
//! belonging to another tenant — cross-workspace privacy is enforced
//! at the store layer (the [`ChannelMessageStore`] is tenant-scoped).
//!
//! **History (SDS8).** Called with a session capability token
//! (`crate::data_auth::is_session_tool_route`), search-messages and
//! recent-history also read the history of the sources the token lists and
//! the configuration offers to agents (`specs/Sensitive-Data-Sources.md`
//! § "Delivery to agents"), through the same governed, budgeted, masked and
//! audited path as `/api/v1/history` (`crate::handlers::history`). The
//! results come in a separate `history` field, so the response's shape is
//! unchanged; a refused history read serves no history and is reported in
//! `historyError`.
//!
//! A session token is served **only** the history. The live buffer
//! (`channel_messages`, the team chats a bot relays) is not a source a token
//! can list, so its `messages` stay empty for a session, and a token that
//! lists no history source is refused before the handler
//! (`crate::data_auth`), as every session token was before SDS8. Without a
//! session token nothing changes.

use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;
use ah_domain_types::conversation::{
    ConversationTranscript, HISTORY_MODEL_SOURCES, HistorySearchHit,
};
use ah_local_db::{ChannelMessageFilter, ChannelMessageRecord, ChannelMessageStore, TenantContext};
use axum::{Extension, Json, extract::State};
use serde::{Deserialize, Serialize};

/// The history sources a chat tool reads for `principal`: those its session
/// token lists and the configuration offers; `None` when it is not a session
/// or holds no history grant.
fn history_sources_of(
    state: &AppState,
    principal: Option<&DataPrincipal>,
) -> Option<Vec<&'static str>> {
    let Some(DataPrincipal::AgentSession { sources, .. }) = principal else {
        return None;
    };
    if !HISTORY_MODEL_SOURCES.iter().any(|source| sources.iter().any(|s| s == source)) {
        return None;
    }
    super::history::effective_sources(state, principal, None).ok()
}

/// Whether the caller presented a session capability token. Such a caller
/// is an agent session, whose reads are bounded by the sources its token
/// lists: the live buffer is none of them (module docs).
fn is_agent_session(principal: Option<&DataPrincipal>) -> bool {
    matches!(principal, Some(DataPrincipal::AgentSession { .. }))
}

/// A refused history read, as the chat tools report it (never content).
fn history_error_of(error: &ServerError) -> String {
    format!("{}: {error}", error_status(error))
}

fn error_status(error: &ServerError) -> u16 {
    match error {
        ServerError::DataSourceNotGranted(_)
        | ServerError::DisjointDataSourcePolicy(_)
        | ServerError::Forbidden(_)
        | ServerError::StepUpRequired { .. } => 403,
        ServerError::ReadBudgetExhausted { .. } => 429,
        ServerError::BadRequest(_) => 400,
        ServerError::NotFound(_) => 404,
        _ => 503,
    }
}

/// Request body for `POST /api/v1/chat/tools/search-messages`.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchMessagesRequest {
    /// Substring to look for in `content`.  Case-sensitive — callers
    /// pre-lowercase when they want case-insensitive matching.
    pub query: String,
    /// Optional chat-platform filter (`"telegram"`, ...).
    #[serde(default)]
    pub channel_type: Option<String>,
    /// Optional room filter (`platform_chat_id`).  When omitted, the
    /// query covers every room in the tenant.
    #[serde(default)]
    pub room_id: Option<String>,
    /// Optional inclusive lower bound on `timestamp` (Unix seconds).
    #[serde(default)]
    pub since: Option<i64>,
    /// Cap on the number of results returned.  Defaults to 50; clamped
    /// to [1, 500].
    #[serde(default)]
    pub limit: Option<i64>,
}

/// One result row in the search response.
#[derive(Debug, Clone, Serialize)]
pub struct SearchedMessage {
    /// Auto-assigned row id.
    pub id: i64,
    /// Chat platform identifier.
    pub channel_type: String,
    /// Platform-side chat id.
    pub room_id: String,
    /// Platform-side message id (None for outbound rows the agent
    /// generated).
    pub external_message_id: Option<String>,
    /// Unix timestamp.
    pub timestamp: i64,
    /// `"inbound"` or `"outbound"`.
    pub direction: String,
    /// Sender identifier.
    pub sender: String,
    /// Message text.
    pub content: String,
}

impl From<ChannelMessageRecord> for SearchedMessage {
    fn from(r: ChannelMessageRecord) -> Self {
        Self {
            id: r.id,
            channel_type: r.channel_type,
            room_id: r.conversation_id,
            external_message_id: r.external_message_id,
            timestamp: r.timestamp,
            direction: r.direction.as_str().to_string(),
            sender: r.sender,
            content: r.content,
        }
    }
}

/// Response from `POST /api/v1/chat/tools/search-messages`.
#[derive(Debug, Clone, Serialize)]
pub struct SearchMessagesResponse {
    /// Matched messages, ordered by `timestamp` ascending.
    pub messages: Vec<SearchedMessage>,
    /// SDS8: matching history conversations, for a session granted a history
    /// source (absent otherwise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<HistorySearchHit>>,
    /// SDS8: why the history was not searched, when the read was refused.
    #[serde(rename = "historyError", skip_serializing_if = "Option::is_none")]
    pub history_error: Option<String>,
}

/// `POST /api/v1/chat/tools/search-messages`.
pub async fn search_messages(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    principal: Option<Extension<DataPrincipal>>,
    Json(req): Json<SearchMessagesRequest>,
) -> Result<Json<SearchMessagesResponse>, ServerError> {
    let principal = principal.map(|Extension(principal)| principal);
    let limit = req.limit.unwrap_or(50).clamp(1, 500);
    let matched: Vec<SearchedMessage> = if is_agent_session(principal.as_ref()) {
        // A session token is served the history only (module docs).
        Vec::new()
    } else {
        let store = ChannelMessageStore::for_database(state.db.as_ref(), &tenant);

        // For Slice 2 we list with the structured filters that the store
        // supports natively (channel_type, conversation_id, since), then
        // post-filter by substring.  The store is tenant-scoped so cross-
        // workspace messages never surface.
        let filter = ChannelMessageFilter {
            channel_type: req.channel_type.clone(),
            conversation_id: req.room_id.clone(),
            session_id: None,
            since_timestamp: req.since,
            // Pull more than `limit` from the store so the substring
            // post-filter has headroom; the response is then capped to
            // `limit`.  Cap the pre-filter pull at a sane 2000 rows.
            limit: Some((limit * 4).min(2000)),
        };
        let rows = store
            .list(&filter)
            .await
            .map_err(|e| ServerError::Internal(format!("channel_messages list: {e}")))?;

        let needle = req.query.as_str();
        rows.into_iter()
            .filter(|r| needle.is_empty() || r.content.contains(needle))
            .take(limit as usize)
            .map(SearchedMessage::from)
            .collect()
    };

    let (history, history_error) = match history_sources_of(&state, principal.as_ref()) {
        None => (None, None),
        Some(sources) => {
            let tenant_extension = Extension(tenant.clone());
            let searched = match ah_local_db::history::query::HistoryQuery::parse(&req.query) {
                Ok(query) => {
                    // The live chat tools carry no team context: on a
                    // multi-tenant server they reach no coding session.
                    super::history::search_for(
                        &state,
                        principal.as_ref(),
                        Some(&tenant_extension),
                        &super::history::HistoryAudience::default(),
                        &sources,
                        &query,
                        &super::history::HistoryFilterParams::default(),
                        limit as usize,
                    )
                    .await
                }
                Err(error) => Err(ServerError::BadRequest(error.to_string())),
            };
            match searched {
                Ok(served) => (Some(served.results.hits), None),
                Err(error) => (Some(Vec::new()), Some(history_error_of(&error))),
            }
        }
    };

    Ok(Json(SearchMessagesResponse {
        messages: matched,
        history,
        history_error,
    }))
}

/// Request body for `POST /api/v1/chat/tools/get-user`.
#[derive(Debug, Clone, Deserialize)]
pub struct GetUserRequest {
    /// Network identifier (`"telegram"`).  M7 only ships Telegram.
    pub network: String,
    /// Platform-side chat id used as the lookup context (Telegram's
    /// `getChatMember` needs both `chat_id` and `user_id`).
    pub room_id: String,
    /// Platform-side user id to look up.
    pub platform_user_id: String,
}

/// One user surfaced by `chat_get_user`.
#[derive(Debug, Clone, Serialize)]
pub struct ChatUserView {
    /// Platform-side stable user id (stringified).
    pub platform_user_id: String,
    /// Optional `@username` (without leading `@`).
    pub username: Option<String>,
    /// Optional display name (first + last name, when present).
    pub display_name: Option<String>,
}

/// AH-binding status surfaced alongside a chat user.
#[derive(Debug, Clone, Serialize)]
pub struct AhBindingStatus {
    /// Owning tenant id.
    pub org_id: String,
}

/// Response from `POST /api/v1/chat/tools/get-user`.
#[derive(Debug, Clone, Serialize)]
pub struct GetUserResponse {
    /// The looked-up user.
    pub user: ChatUserView,
    /// `Some(_)` when the user has an active `chat_user_bindings` row,
    /// else `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ah_binding_status: Option<AhBindingStatus>,
}

/// `POST /api/v1/chat/tools/get-user`.
pub async fn get_user(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<GetUserRequest>,
) -> Result<Json<GetUserResponse>, ServerError> {
    if req.network != "telegram" {
        return Err(ServerError::BadRequest(format!(
            "unsupported chat network '{}'; supported: [\"telegram\"]",
            req.network
        )));
    }
    let api = state.platform_telegram_client.clone().ok_or_else(|| {
        ServerError::NotImplemented("platform Telegram bot is not configured".to_string())
    })?;
    let chat_id: i64 = req
        .room_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("invalid room_id '{}'", req.room_id)))?;
    let user_id: i64 = req.platform_user_id.parse().map_err(|_| {
        ServerError::BadRequest(format!(
            "invalid platform_user_id '{}'",
            req.platform_user_id
        ))
    })?;

    let member = api
        .get_chat_member(chat_id, user_id)
        .await
        .map_err(|e| ServerError::Internal(format!("getChatMember: {e}")))?;
    let user = chat_user_view_from_member(&member);

    // Enrich with AH binding status.
    let binding = state
        .chat_bindings
        .get_active_for_tenant(
            &req.network,
            &req.platform_user_id,
            tenant.org_id().as_str(),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("chat_bindings lookup: {e}")))?
        .filter(|b| b.is_active());
    let ah_binding_status = binding.map(|b| AhBindingStatus { org_id: b.org_id });

    Ok(Json(GetUserResponse {
        user,
        ah_binding_status,
    }))
}

fn chat_user_view_from_member(m: &ah_bot_manager::ChatMember) -> ChatUserView {
    let display_name = match (m.user.first_name.as_deref(), m.user.last_name.as_deref()) {
        (Some(f), Some(l)) if !l.is_empty() => Some(format!("{f} {l}")),
        (Some(f), _) => Some(f.to_string()),
        (None, Some(l)) => Some(l.to_string()),
        _ => None,
    };
    ChatUserView {
        platform_user_id: m.user.id.to_string(),
        username: m.user.username.clone(),
        display_name,
    }
}

/// Request body for `POST /api/v1/chat/tools/list-room-members`.
#[derive(Debug, Clone, Deserialize)]
pub struct ListRoomMembersRequest {
    /// Network identifier (`"telegram"`).
    pub network: String,
    /// Platform-side chat id whose admins (Telegram) / members
    /// (other networks) we list.
    pub room_id: String,
}

/// One member entry in the response.
#[derive(Debug, Clone, Serialize)]
pub struct RoomMemberView {
    /// Platform-side stable user id.
    pub platform_user_id: String,
    /// Optional `@username` (without leading `@`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// Optional display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Network-side role / status (`"creator"`, `"administrator"`, ...).
    pub status: String,
    /// AH-binding status for this user, or `None` when unbound.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ah_binding_status: Option<AhBindingStatus>,
}

/// Response from `POST /api/v1/chat/tools/list-room-members`.
#[derive(Debug, Clone, Serialize)]
pub struct ListRoomMembersResponse {
    /// Listed members.
    pub members: Vec<RoomMemberView>,
    /// Approximate total member count (Telegram `getChatMembersCount`).
    /// Useful so the caller can render `N admins / M total`.
    pub total_members: Option<u32>,
}

/// `POST /api/v1/chat/tools/list-room-members`.
pub async fn list_room_members(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<ListRoomMembersRequest>,
) -> Result<Json<ListRoomMembersResponse>, ServerError> {
    if req.network != "telegram" {
        return Err(ServerError::BadRequest(format!(
            "unsupported chat network '{}'; supported: [\"telegram\"]",
            req.network
        )));
    }
    let api = state.platform_telegram_client.clone().ok_or_else(|| {
        ServerError::NotImplemented("platform Telegram bot is not configured".to_string())
    })?;
    let chat_id: i64 = req
        .room_id
        .parse()
        .map_err(|_| ServerError::BadRequest(format!("invalid room_id '{}'", req.room_id)))?;

    let admins = api
        .get_chat_administrators(chat_id)
        .await
        .map_err(|e| ServerError::Internal(format!("getChatAdministrators: {e}")))?;
    let total = api.get_chat_members_count(chat_id).await.ok();

    let mut members: Vec<RoomMemberView> = Vec::with_capacity(admins.len());
    for member in admins {
        let platform_user_id = member.user.id.to_string();
        let user_view = chat_user_view_from_member(&member);
        let binding = state
            .chat_bindings
            .get_active_for_tenant(&req.network, &platform_user_id, tenant.org_id().as_str())
            .await
            .map_err(|e| ServerError::Internal(format!("chat_bindings lookup: {e}")))?
            .filter(|b| b.is_active());
        let ah_binding_status = binding.map(|b| AhBindingStatus { org_id: b.org_id });
        members.push(RoomMemberView {
            platform_user_id,
            username: user_view.username,
            display_name: user_view.display_name,
            status: member.status,
            ah_binding_status,
        });
    }

    Ok(Json(ListRoomMembersResponse {
        members,
        total_members: total,
    }))
}

/// Request body for `POST /api/v1/chat/tools/recent-history`.
#[derive(Debug, Clone, Deserialize)]
pub struct RecentHistoryRequest {
    /// Optional channel-platform filter.
    #[serde(default)]
    pub channel_type: Option<String>,
    /// Platform-side chat id whose history we want.
    pub room_id: String,
    /// Cap on the number of rows returned.  Defaults to 20; clamped
    /// to [1, 200].
    #[serde(default)]
    pub n: Option<i64>,
}

/// Response from `POST /api/v1/chat/tools/recent-history`.
#[derive(Debug, Clone, Serialize)]
pub struct RecentHistoryResponse {
    /// The most-recent N messages, ordered by `timestamp` ascending
    /// (oldest first; the caller renders them as a transcript).
    pub messages: Vec<SearchedMessage>,
    /// SDS8: the last N messages of the history conversation `room_id`
    /// names (its id or its platform id), for a session granted its source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<ConversationTranscript>,
    /// SDS8: why the history was not read, when the read was refused.
    #[serde(rename = "historyError", skip_serializing_if = "Option::is_none")]
    pub history_error: Option<String>,
}

/// `POST /api/v1/chat/tools/recent-history`.
///
/// Slack-Chat M4: when the buffered `channel_messages` store has no
/// rows for a Slack room (e.g. the bot was just invited; nothing has
/// been buffered yet), fall back to the Slack adapter's
/// `conversations.history` call.  The adapter consults its own
/// rate-limit cache (see [`crate::handlers::chat_tools::recent_history`]
/// implementation and `ah_bot_manager::RealSlackApiClient`'s history
/// cache) so a 429 reply from Slack does not surface to the agent —
/// the cached (or empty) result is served instead.  Errors from the
/// adapter are swallowed; the tool returns whatever the buffered
/// store had (possibly empty) rather than failing the agent's
/// invocation.
pub async fn recent_history(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    principal: Option<Extension<DataPrincipal>>,
    Json(req): Json<RecentHistoryRequest>,
) -> Result<Json<RecentHistoryResponse>, ServerError> {
    let principal = principal.map(|Extension(principal)| principal);
    let limit = req.n.unwrap_or(20).clamp(1, 200);
    if is_agent_session(principal.as_ref()) {
        // A session token is served the history only (module docs): neither
        // the live buffer nor the Slack fallback below.
        let (history, history_error) =
            recent_history_of(&state, &tenant, principal.as_ref(), &req.room_id, limit).await;
        return Ok(Json(RecentHistoryResponse {
            messages: Vec::new(),
            history,
            history_error,
        }));
    }
    let store = ChannelMessageStore::for_database(state.db.as_ref(), &tenant);
    let filter = ChannelMessageFilter {
        channel_type: req.channel_type.clone(),
        conversation_id: Some(req.room_id.clone()),
        session_id: None,
        since_timestamp: None,
        // Over-fetch by a small margin so the post-trim window is
        // exact; the store orders ascending so we slice from the tail.
        limit: Some(limit.saturating_add(100).min(2000)),
    };
    let rows = store
        .list(&filter)
        .await
        .map_err(|e| ServerError::Internal(format!("channel_messages list: {e}")))?;
    let take = limit as usize;
    let start = rows.len().saturating_sub(take);
    let buffered: Vec<SearchedMessage> =
        rows.into_iter().skip(start).map(SearchedMessage::from).collect();

    // Slack-Chat M4 cold-cache fallback: when the buffered store is
    // empty AND the caller asked for Slack history, try the adapter's
    // `conversations.history`.  Any error (including rate-limit) is
    // swallowed — the agent gets back whatever the buffered store had.
    if buffered.is_empty() && req.channel_type.as_deref() == Some("slack") {
        let merged =
            try_slack_conversations_history_fallback(&state, &tenant, &req.room_id, limit).await;
        let (history, history_error) =
            recent_history_of(&state, &tenant, principal.as_ref(), &req.room_id, limit).await;
        return Ok(Json(RecentHistoryResponse {
            messages: merged,
            history,
            history_error,
        }));
    }

    let (history, history_error) =
        recent_history_of(&state, &tenant, principal.as_ref(), &req.room_id, limit).await;
    Ok(Json(RecentHistoryResponse {
        messages: buffered,
        history,
        history_error,
    }))
}

/// SDS8: the history part of recent-history for a granted session.
async fn recent_history_of(
    state: &AppState,
    tenant: &TenantContext,
    principal: Option<&DataPrincipal>,
    room: &str,
    limit: i64,
) -> (Option<ConversationTranscript>, Option<String>) {
    let Some(sources) = history_sources_of(state, principal) else {
        return (None, None);
    };
    let tenant = Extension(tenant.clone());
    match super::history::recent_messages_for(
        state,
        principal,
        Some(&tenant),
        &super::history::HistoryAudience::default(),
        &sources,
        room,
        usize::try_from(limit).unwrap_or(20),
    )
    .await
    {
        Ok(transcript) => (transcript, None),
        Err(error) => (None, Some(history_error_of(&error))),
    }
}

/// Best-effort cold-cache fallback: query the Slack adapter's
/// `conversations.history` for `room_id`.  Returns an empty vec on
/// any error (rate-limit, network failure, missing install) — the
/// agent's invocation MUST NOT fail just because Slack throttled us.
async fn try_slack_conversations_history_fallback(
    state: &AppState,
    tenant: &TenantContext,
    room_id: &str,
    limit: i64,
) -> Vec<SearchedMessage> {
    // Resolve any active Slack install for this tenant — the
    // `conversations.history` call uses the install's token + the
    // configured Slack API base URL.
    let install = match state
        .chat_org_installs
        .list_active_for_tenant("slack", tenant.org_id().as_str())
        .await
    {
        Ok(mut rows) if !rows.is_empty() => rows.remove(0),
        _ => return Vec::new(),
    };
    let Some(resolver) = state.slack_api_per_row.as_ref() else {
        // No per-row resolver wired (e.g. production without a
        // dispatcher).  We could construct a fresh RealSlackApiClient
        // here, but without a cache it would be useless — and any
        // production path with Slack installed will have configured a
        // resolver.
        return Vec::new();
    };
    let client = resolver.resolve(&install);
    let org = crate::slack_inbound::install_to_org(&install);
    let take = limit.clamp(1, 200) as usize;
    match client.conversations_history(&org, room_id, take).await {
        Ok(messages) => messages
            .into_iter()
            .map(|m| SearchedMessage {
                id: 0,
                channel_type: "slack".to_string(),
                room_id: room_id.to_string(),
                external_message_id: Some(m.ts),
                timestamp: 0,
                direction: "inbound".to_string(),
                sender: m.user,
                content: m.text,
            })
            .collect(),
        Err(err) => {
            tracing::info!(
                error = ?err,
                channel = %room_id,
                "recent_history: conversations.history fallback failed; returning empty"
            );
            Vec::new()
        }
    }
}
