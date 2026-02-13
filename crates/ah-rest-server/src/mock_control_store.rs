// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session and Draft stores that integrate with MockControlState
//!
//! Provides tenant-isolated storage for E2E tests using the mock control API.
//!
//! # Concurrency Design
//!
//! This store uses the optimized `MockControlState` which provides:
//! - Per-tenant fine-grained locking via DashMap
//! - O(1) session lookups via global session index
//! - Co-located broadcasters with sessions to eliminate dual-lock acquisition

use crate::mock_control::{MockControlState, TenantKey};
use crate::models::{InternalSession, SessionStore};
use ah_rest_api_contract::LogEntry;
use ah_rest_api_contract::{FilterQuery, LogQuery, Session, SessionEvent, SessionStatus};
use async_trait::async_trait;
use std::collections::HashMap;
use tokio::sync::{RwLock, broadcast};

/// SessionStore backed by MockControlState with tenant isolation.
///
/// Uses the optimized MockControlState for:
/// - O(1) session lookups via global session index
/// - Per-tenant locking via DashMap (no global lock contention)
/// - Broadcasters co-located with sessions (single-lock event pushing)
#[derive(Clone)]
pub struct MockControlSessionStore {
    mock_state: MockControlState,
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
            events: std::sync::Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Push an event through the broadcast channel for a given session.
    /// Uses O(1) lookup via session index.
    async fn push_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        // Persist history so late SSE subscribers can replay events via get_session_events().
        {
            let mut events = self.events.write().await;
            events.entry(session_id.to_string()).or_default().push(event.clone());
        }

        // Use O(1) index lookup to find tenant, then push event
        if let Some(tenant_key) = self.mock_state.get_tenant_key_for_session(session_id) {
            if let Some(tenant) = self.mock_state.get_tenant(&tenant_key) {
                tenant.push_event(session_id, event);
            }
        }
        Ok(())
    }

    /// Extract tenant key from filter query.
    /// Uses tenant_id and project_id from query params, with defaults.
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

                // Create a broadcast channel for this session so subscribers
                // (e.g. ACP gateway connections) can receive live events.
                let (tx, _) = broadcast::channel(128);
                let now_ms = chrono::Utc::now().timestamp_millis() as u64;

                // Add session and broadcaster to tenant state (single lock acquisition)
                {
                    let mut tenant = self.mock_state.get_or_create_tenant(tenant_key.clone());
                    tenant.add_session(session);
                    tenant.add_broadcaster(session_id.clone(), tx);
                }

                // Register session in global index for O(1) lookups
                self.mock_state.register_session(session_id.clone(), tenant_key.clone());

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
        // O(1) lookup via session index instead of O(T×S) search
        if let Some((_, session)) = self.mock_state.get_session_by_id(session_id) {
            return Ok(Some(InternalSession {
                session,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                logs: Vec::new(),
                events: Vec::new(),
                observed_timeline: None,
            }));
        }

        Ok(None)
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        // O(1) lookup via session index
        let previous_status =
            if let Some(tenant_key) = self.mock_state.get_tenant_key_for_session(session_id) {
                if let Some(mut tenant) = self.mock_state.get_tenant_mut(&tenant_key) {
                    if let Some(existing) = tenant.get_session_mut(session_id) {
                        let prev = existing.status.clone();
                        *existing = session.session.clone();
                        Some(prev)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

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
        // O(1) lookup via session index
        if let Some(tenant_key) = self.mock_state.get_tenant_key_for_session(session_id) {
            if let Some(mut tenant) = self.mock_state.get_tenant_mut(&tenant_key) {
                // Removes session and its broadcaster
                tenant.remove_session(session_id);
            }
        }

        // Remove from global session index
        self.mock_state.unregister_session(session_id);
        self.events.write().await.remove(session_id);

        Ok(())
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        let tenant_key = self.extract_tenant_key(filters);

        if let Some(tenant) = self.mock_state.get_tenant(&tenant_key) {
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
        // O(1) lookup via session index, then subscribe to broadcaster
        let tenant_key = self.mock_state.get_tenant_key_for_session(session_id)?;
        let tenant = self.mock_state.get_tenant(&tenant_key)?;
        tenant.subscribe(session_id)
    }
}
