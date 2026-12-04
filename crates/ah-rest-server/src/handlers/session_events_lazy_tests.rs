// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/sessions/{id}/events` answers before the session's history
//! is loaded (M2f of the Status Row plan; LLM-Request-Capture.md LRC-AREQ1,
//! "Remote proxy").
//!
//! A device recorder's usage stream stalled while the hub loaded the
//! session's whole history: the handler awaited the load before it returned
//! the response, so not even the remote proxy's usage records, which do not
//! come from that history, reached the client until it finished. These tests
//! hold the history load on a gate and require the response, and the usage
//! records, before the gate opens.
//!
//! The one stand-in is [`GatedHistoryStore`]: the real mock-dependencies
//! session store behind a wrapper whose `get_session_events` waits for the
//! test to open the gate. It is the only way to make "the history load is
//! slow" deterministic; every other call goes to the real store unchanged.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::Semaphore;

use super::{ProxyUsageFrames, SessionSseStream, build_session_event_sse};
use crate::handlers::topic_event_stream::StreamCursor;
use crate::models::SessionStore;
use ah_rest_api_contract::SessionEvent;
use ah_rest_api_contract::redaction::RedactionPolicy;

/// The real session store, with its history read held until the gate opens.
struct GatedHistoryStore {
    inner: Arc<dyn SessionStore>,
    gate: Arc<Semaphore>,
}

#[async_trait]
impl ah_local_db::session_git_state::Store for GatedHistoryStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        self.inner.inspection_load(id).await
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        self.inner.inspection_cas(id, expected, value).await
    }
}

#[async_trait]
impl SessionStore for GatedHistoryStore {
    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        self.inner.publish_recorder_terminal_status(id, status).await
    }

    fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
        self.inner.session_delivery_pool()
    }

    fn session_delivery_store(
        &self,
        org_id: &str,
    ) -> Option<ah_local_db::SessionDeliveryStore<'_>> {
        self.inner.session_delivery_store(org_id)
    }

    fn session_delivery_worker_store(&self) -> Option<ah_local_db::SessionDeliveryStore<'_>> {
        self.inner.session_delivery_worker_store()
    }

    async fn create_session(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<Vec<String>> {
        self.inner.create_session(request).await
    }

    async fn get_session(
        &self,
        session_id: &str,
    ) -> anyhow::Result<Option<crate::models::InternalSession>> {
        self.inner.get_session(session_id).await
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &crate::models::InternalSession,
    ) -> anyhow::Result<()> {
        self.inner.update_session(session_id, session).await
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        self.inner.delete_session(session_id).await
    }

    async fn list_sessions(
        &self,
        filters: &ah_rest_api_contract::FilterQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::Session>> {
        self.inner.list_sessions(filters).await
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.inner.add_session_event(session_id, event).await
    }

    async fn add_session_log(
        &self,
        session_id: &str,
        log: ah_rest_api_contract::LogEntry,
    ) -> anyhow::Result<()> {
        self.inner.add_session_log(session_id, log).await
    }

    async fn get_session_logs(
        &self,
        session_id: &str,
        query: &ah_rest_api_contract::LogQuery,
    ) -> anyhow::Result<Vec<ah_rest_api_contract::LogEntry>> {
        self.inner.get_session_logs(session_id, query).await
    }

    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        // Held until the test opens the gate: the slow history load.
        let _open = self.gate.acquire().await.expect("the gate is never closed");
        self.inner.get_session_events(session_id).await
    }

    async fn project_persisted_delivery_event(
        &self,
        session_id: &str,
        org_id: &str,
        sequence: i64,
        operation_id: &str,
        operation_event_index: usize,
        event: SessionEvent,
    ) -> anyhow::Result<()> {
        self.inner
            .project_persisted_delivery_event(
                session_id,
                org_id,
                sequence,
                operation_id,
                operation_event_index,
                event,
            )
            .await
    }
}

/// A mock-dependencies state whose session history is held on `gate`.
async fn gated_state(id: &str, gate: &Arc<Semaphore>) -> crate::state::AppState {
    let config = crate::ServerConfig {
        deployment_mode: crate::DeploymentMode::SingleUser,
        ..crate::ServerConfig::default()
    };
    let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    state
        .session_store
        .add_session_event(
            id,
            SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                "from the stored history".to_string(),
                None,
                1,
            ),
        )
        .await
        .expect("store a history event");
    state.session_store = Arc::new(GatedHistoryStore {
        inner: Arc::clone(&state.session_store),
        gate: Arc::clone(gate),
    });
    state
}

/// One usage frame, as the remote proxy's records reach the stream.
fn usage_frames(marker: &'static str) -> ProxyUsageFrames {
    let frames: SessionSseStream = Box::pin(
        futures::stream::once(async move {
            Ok(axum::response::sse::Event::default().event("session").data(marker))
        })
        .chain(futures::stream::pending()),
    );
    ProxyUsageFrames {
        frames,
        announced: true,
    }
}

/// The response body's text until `want` appears, within `limit`.
async fn read_until(
    body: &mut (impl futures::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
    seen: &mut String,
    want: &str,
    limit: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while !seen.contains(want) {
        match tokio::time::timeout_at(deadline, body.next()).await {
            Ok(Some(Ok(bytes))) => seen.push_str(&String::from_utf8_lossy(&bytes)),
            _ => return false,
        }
    }
    true
}

/// The remote proxy's usage records reach the client while the session's
/// history is still loading, and the history follows once it is read.
#[tokio::test]
async fn usage_records_flow_before_the_history_load_finishes() {
    let gate = Arc::new(Semaphore::new(0));
    let state = gated_state("lazy-session", &gate).await;
    let cursor = StreamCursor {
        after: None,
        kinds: None,
    };

    let sse = tokio::time::timeout(
        Duration::from_secs(2),
        build_session_event_sse(
            &state,
            "lazy-session",
            cursor,
            RedactionPolicy::None,
            Some(usage_frames("usage-record-1")),
        ),
    )
    .await
    .expect("the response is returned while the history is still loading")
    .expect("the stream is built");

    use axum::response::IntoResponse;
    let mut body = sse.into_response().into_body().into_data_stream();
    let mut seen = String::new();
    assert!(
        read_until(
            &mut body,
            &mut seen,
            "usage-record-1",
            Duration::from_secs(2)
        )
        .await,
        "the usage record arrives before the history is loaded; got {seen:?}"
    );
    // The history stage ends with its `prevented_halts` publication (and any
    // stored event carries the timeline's SSE id); neither has come yet.
    assert!(
        !seen.contains("prevented_halts") && !seen.contains("id:"),
        "the history was not read yet: {seen:?}"
    );

    // Control: once the load finishes, the history follows on the same stream.
    gate.add_permits(1);
    assert!(
        read_until(
            &mut body,
            &mut seen,
            "prevented_halts",
            Duration::from_secs(5)
        )
        .await,
        "the stored history follows once it is read; got {seen:?}"
    );
}
