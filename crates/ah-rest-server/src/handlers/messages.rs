// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Channel message history endpoint.
//!
//! Backs `ah messages list`, which the Telegram-chat dispatcher tells the
//! agent to invoke for context.  Read-only: outbound messages are produced
//! by the dispatcher subscribing to the agent's session events, not by an
//! API call.

use crate::ServerResult;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::{
    ChannelMessageDirection, ChannelMessageFilter, ChannelMessageStore, TenantContext,
};
use axum::Extension;
use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Query parameters for [`list_messages`].
#[derive(Debug, Deserialize)]
pub struct ListMessagesQuery {
    /// Restrict to one channel (`telegram`, `slack`, ...).
    pub channel: Option<String>,
    /// Restrict to one conversation (Telegram `chat_id` etc.).
    pub conversation_id: Option<String>,
    /// Restrict to one session id (matches `AH_CHAT_SESSION_ID`).
    pub session_id: Option<String>,
    /// Inclusive lower bound on the message `timestamp` (unix seconds).
    pub since_timestamp: Option<i64>,
    /// Cap on the number of rows returned.
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ChannelMessageDto {
    pub id: i64,
    pub channel_type: String,
    pub conversation_id: String,
    pub external_message_id: Option<String>,
    pub timestamp: i64,
    pub direction: String,
    pub sender: String,
    pub content: String,
    pub session_id: Option<String>,
    pub created_at: String,
}

/// `GET /api/v1/messages`
///
/// Returns persisted channel messages (Telegram, Slack, email) ordered
/// oldest-first, tenant-scoped via the [`TenantContext`] middleware.
pub async fn list_messages(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(params): Query<ListMessagesQuery>,
) -> ServerResult<Json<Vec<ChannelMessageDto>>> {
    let store = ChannelMessageStore::for_database(state.db.as_ref(), &tenant_ctx);
    let filter = ChannelMessageFilter {
        channel_type: params.channel,
        conversation_id: params.conversation_id,
        session_id: params.session_id,
        since_timestamp: params.since_timestamp,
        limit: params.limit,
    };
    let rows = store
        .list(&filter)
        .await
        .map_err(|e| ServerError::Internal(format!("list channel messages: {e}")))?;

    let dtos = rows
        .into_iter()
        .map(|row| ChannelMessageDto {
            id: row.id,
            channel_type: row.channel_type,
            conversation_id: row.conversation_id,
            external_message_id: row.external_message_id,
            timestamp: row.timestamp,
            direction: match row.direction {
                ChannelMessageDirection::Inbound => "inbound".to_string(),
                ChannelMessageDirection::Outbound => "outbound".to_string(),
            },
            sender: row.sender,
            content: row.content,
            session_id: row.session_id,
            created_at: row.created_at,
        })
        .collect();

    Ok(Json(dtos))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_local_db::{ChannelMessageRecord, Database, TenantId};
    use axum::{Router, body::Body, http::Request, routing::get};
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn router_with_state() -> (Router, Arc<Database>, TenantContext) {
        let db = Arc::new(Database::open_in_memory().await.unwrap());
        let tenant =
            TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
        let config = crate::config::ServerConfig::default();
        let state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .unwrap()
            .into_state();
        // Swap the AppState's in-memory db for ours so the test seeds and the
        // handler share the same backend.
        let state = AppState {
            db: db.clone(),
            ..state
        };
        let app = Router::new()
            .route("/messages", get(list_messages))
            .with_state(state)
            .layer(Extension(tenant.clone()));
        (app, db, tenant)
    }

    fn make_record(
        channel: &str,
        conv: &str,
        ts: i64,
        direction: ChannelMessageDirection,
        content: &str,
    ) -> ChannelMessageRecord {
        ChannelMessageRecord {
            id: 0,
            channel_type: channel.to_string(),
            conversation_id: conv.to_string(),
            external_message_id: None,
            timestamp: ts,
            direction,
            sender: "alice".to_string(),
            content: content.to_string(),
            session_id: None,
            created_at: String::new(),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn returns_empty_list_when_no_messages() {
        let (app, _db, _tenant) = router_with_state().await;
        let req = Request::builder().uri("/messages").body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), 200);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let messages: Vec<ChannelMessageDto> = serde_json::from_slice(&body).unwrap();
        assert!(messages.is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn returns_persisted_messages_oldest_first() {
        let (app, db, tenant) = router_with_state().await;
        let store = ChannelMessageStore::new(db.pool(), &tenant);
        store
            .insert(&make_record(
                "telegram",
                "42",
                1700000100,
                ChannelMessageDirection::Outbound,
                "second",
            ))
            .await
            .unwrap();
        store
            .insert(&make_record(
                "telegram",
                "42",
                1700000000,
                ChannelMessageDirection::Inbound,
                "first",
            ))
            .await
            .unwrap();

        let req = Request::builder().uri("/messages").body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let messages: Vec<ChannelMessageDto> = serde_json::from_slice(&body).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "first");
        assert_eq!(messages[0].direction, "inbound");
        assert_eq!(messages[1].content, "second");
        assert_eq!(messages[1].direction, "outbound");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn filters_by_channel_and_conversation() {
        let (app, db, tenant) = router_with_state().await;
        let store = ChannelMessageStore::new(db.pool(), &tenant);
        for (chan, conv, ts, content) in [
            ("telegram", "42", 1700000000, "tg-42"),
            ("telegram", "99", 1700000100, "tg-99"),
            ("slack", "C1", 1700000200, "slack-c1"),
        ] {
            store
                .insert(&make_record(
                    chan,
                    conv,
                    ts,
                    ChannelMessageDirection::Inbound,
                    content,
                ))
                .await
                .unwrap();
        }

        let req = Request::builder()
            .uri("/messages?channel=telegram&conversation_id=42")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let messages: Vec<ChannelMessageDto> = serde_json::from_slice(&body).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "tg-42");
    }
}
