// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session and Draft stores that integrate with MockControlState
//!
//! Provides tenant-isolated storage for E2E tests using the mock control API.

use crate::mock_control::{MockControlState, TenantKey};
use crate::models::{InternalSession, SessionStore};
use ah_rest_api_contract::LogEntry;
use ah_rest_api_contract::{FilterQuery, LogQuery, Session, SessionEvent, SessionStatus};
use async_trait::async_trait;
use std::collections::HashMap;
use tokio::sync::{RwLock, broadcast};

/// SessionStore backed by MockControlState with tenant isolation.
///
/// Maintains per-session broadcast channels so that ACP gateway connections
/// can receive live session event notifications (e.g. status transitions).
#[derive(Clone)]
pub struct MockControlSessionStore {
    mock_state: MockControlState,
    /// Per-session event broadcasters for live subscription.
    broadcasters: std::sync::Arc<RwLock<HashMap<String, broadcast::Sender<SessionEvent>>>>,
    /// Per-session event history so SSE subscribers can replay past events.
    ///
    /// This is intentionally in-memory (like InMemorySessionStore) since the mock control
    /// store is only used for E2E tests and local development.
    events: std::sync::Arc<RwLock<HashMap<String, Vec<SessionEvent>>>>,
}

impl MockControlSessionStore {
    pub fn new(mock_state: MockControlState) -> Self {
        Self {
            mock_state,
            broadcasters: std::sync::Arc::new(RwLock::new(HashMap::new())),
            events: std::sync::Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Push an event through the broadcast channel for a given session.
    async fn push_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        // Persist history so late SSE subscribers can replay events via get_session_events().
        {
            let mut events = self.events.write().await;
            events.entry(session_id.to_string()).or_default().push(event.clone());
        }

        let broadcasters = self.broadcasters.read().await;
        if let Some(tx) = broadcasters.get(session_id) {
            // It's fine if there are no active receivers
            let _ = tx.send(event);
        }
        Ok(())
    }

    /// Extract tenant key from session or filter query
    /// Uses tenant_id and project_id from query params, with defaults
    fn extract_tenant_key(&self, filters: &FilterQuery) -> TenantKey {
        TenantKey::new(
            filters.tenant_id.clone().unwrap_or_else(|| "default".to_string()),
            filters.project_id.clone(),
        )
    }
}

#[async_trait]
impl SessionStore for MockControlSessionStore {
    async fn create_session(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<Vec<String>> {
        // Extract tenant key from request
        let tenant_key = TenantKey::new(
            request.tenant_id.clone().unwrap_or_else(|| "default".to_string()),
            request.project_id.clone(),
        );

        let mut session_ids = Vec::new();

        // Create sessions for each agent instance
        for agent_config in &request.agents {
            for _instance in 0..agent_config.count {
                let session_id = uuid::Uuid::new_v4().to_string();

                let session = Session {
                    id: session_id.clone(),
                    tenant_id: request.tenant_id.clone(),
                    project_id: request.project_id.clone(),
                    task: ah_rest_api_contract::TaskInfo {
                        prompt: request.prompt.clone(),
                        attachments: std::collections::HashMap::new(),
                        labels: request.labels.clone(),
                    },
                    agent: agent_config.clone(),
                    runtime: request.runtime.clone(),
                    workspace: ah_rest_api_contract::WorkspaceInfo {
                        snapshot_provider: "git".to_string(),
                        mount_path: "/tmp/workspace".to_string(),
                        host: None,
                        devcontainer_details: None,
                    },
                    vcs: ah_rest_api_contract::VcsInfo {
                        repo_url: request.repo.url.as_ref().map(|u| u.to_string()),
                        branch: request.repo.branch.clone(),
                        commit: request.repo.commit.clone(),
                    },
                    status: ah_rest_api_contract::SessionStatus::Queued,
                    started_at: None,
                    ended_at: None,
                    links: ah_rest_api_contract::SessionLinks {
                        self_link: format!("/api/v1/sessions/{}", session_id),
                        events: format!("/api/v1/sessions/{}/events", session_id),
                        logs: format!("/api/v1/sessions/{}/logs", session_id),
                    },
                };

                // Add to tenant state
                let mut store = self.mock_state.store.write().await;
                let tenant = store.get_or_create_tenant(tenant_key.clone());
                tenant.add_sessions(vec![session]);

                // Create a broadcast channel for this session so subscribers
                // (e.g. ACP gateway connections) can receive live events.
                let (tx, _) = broadcast::channel(128);
                let now_ms = chrono::Utc::now().timestamp_millis() as u64;
                self.broadcasters.write().await.insert(session_id.clone(), tx);
                self.push_event(
                    &session_id,
                    SessionEvent::status(SessionStatus::Queued, now_ms),
                )
                .await?;

                session_ids.push(session_id);
            }
        }

        Ok(session_ids)
    }

    async fn get_session(&self, session_id: &str) -> anyhow::Result<Option<InternalSession>> {
        let store = self.mock_state.store.read().await;

        // Search across all tenants (inefficient but simple for now)
        for tenant_state in store.list_tenants().iter() {
            if let Some(tenant) = store.get_tenant(tenant_state) {
                if let Some(session) = tenant.sessions.iter().find(|s| s.id == session_id) {
                    return Ok(Some(InternalSession {
                        session: session.clone(),
                        created_at: chrono::Utc::now(),
                        updated_at: chrono::Utc::now(),
                        logs: Vec::new(),
                        events: Vec::new(),
                    }));
                }
            }
        }

        Ok(None)
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        let mut store = self.mock_state.store.write().await;

        // Search across all tenants and update, tracking status transitions
        let mut previous_status = None;
        for tenant_key in store.list_tenants().iter() {
            if let Some(tenant) = store.get_tenant_mut(tenant_key) {
                if let Some(existing) = tenant.sessions.iter_mut().find(|s| s.id == session_id) {
                    previous_status = Some(existing.status.clone());
                    *existing = session.session.clone();
                    break;
                }
            }
        }
        drop(store);

        // Broadcast status change event so ACP gateway connections get notified
        if let Some(prev_status) = previous_status {
            if prev_status != session.session.status {
                self.push_event(
                    session_id,
                    SessionEvent::status(
                        session.session.status.clone(),
                        chrono::Utc::now().timestamp_millis() as u64,
                    ),
                )
                .await?;
            }
        }

        Ok(())
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        let mut store = self.mock_state.store.write().await;

        // Search across all tenants and remove
        for tenant_key in store.list_tenants().iter() {
            if let Some(tenant) = store.get_tenant_mut(tenant_key) {
                tenant.sessions.retain(|s| s.id != session_id);
            }
        }
        drop(store);

        // Remove the broadcaster for this session
        self.broadcasters.write().await.remove(session_id);
        self.events.write().await.remove(session_id);

        Ok(())
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        let tenant_key = self.extract_tenant_key(filters);
        let store = self.mock_state.store.read().await;

        if let Some(tenant) = store.get_tenant(&tenant_key) {
            let status_filter = filters.status.as_deref();
            Ok(tenant.get_sessions(status_filter))
        } else {
            Ok(Vec::new())
        }
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.push_event(session_id, event).await
    }

    async fn add_session_log(&self, _session_id: &str, _log: LogEntry) -> anyhow::Result<()> {
        // For now, just accept logs (could store in tenant state later)
        Ok(())
    }

    async fn get_session_logs(
        &self,
        _session_id: &str,
        _query: &LogQuery,
    ) -> anyhow::Result<Vec<LogEntry>> {
        // For mock tests, return empty logs
        Ok(Vec::new())
    }

    async fn get_session_events(&self, _session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        let events = self.events.read().await;
        Ok(events.get(_session_id).cloned().unwrap_or_default())
    }

    fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<broadcast::Receiver<SessionEvent>> {
        // subscribe_session_events is a sync method (no async), so we must
        // use try_read to avoid blocking the runtime.
        let broadcasters = self.broadcasters.try_read().ok()?;
        broadcasters.get(session_id).map(|tx| tx.subscribe())
    }
}
