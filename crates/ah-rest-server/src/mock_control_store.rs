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
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_api_contract::LogEntry;
use ah_rest_api_contract::{FilterQuery, LogQuery, Session, SessionEvent, SessionStatus};
use async_trait::async_trait;
use tokio::sync::broadcast;

/// SessionStore backed by MockControlState with tenant isolation.
///
/// Uses the optimized MockControlState for:
/// - O(1) session lookups via global session index
/// - Per-tenant locking via DashMap (no global lock contention)
/// - Broadcasters co-located with sessions (single-lock event pushing)
#[derive(Clone)]
pub struct MockControlSessionStore {
    mock_state: MockControlState,
}

impl MockControlSessionStore {
    pub fn new(mock_state: MockControlState) -> Self {
        Self { mock_state }
    }

    /// Push an event through the broadcast channel for a given session.
    /// Uses O(1) lookup via session index.
    fn push_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        // Use O(1) index lookup to find tenant, then push event
        if let Some(tenant_key) = self.mock_state.get_tenant_key_for_session(session_id) {
            if let Some(mut tenant) = self.mock_state.get_tenant_mut(&tenant_key) {
                tenant.push_event(session_id, event);
            }
        }
        Ok(())
    }

    /// Extract tenant key from filter query.
    /// Uses org_id and project_id from query params, with defaults.
    fn extract_tenant_key(&self, filters: &FilterQuery) -> TenantKey {
        TenantKey::new(
            filters.org_id.clone().unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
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
        // Store under the scope the CALLER asked for, not the one the request
        // arrived carrying.
        //
        // In SingleUser mode the tenant middleware forces tenant zero and the
        // hardened `create_task` handler overwrites `request.org_id` with it, so
        // `request.org_id` here is always the default tenant and cannot identify
        // the E2E context that issued the write. `current_mock_request_scope()`
        // recovers the caller's intent from the URL query or the request body
        // before that rewrite (see `mock_control::MOCK_REQUEST_SCOPE`), which is
        // what lets `list_sessions_for_tenant` stay per-test isolated instead of
        // folding the entire default tenant into every scoped read.
        let tenant_key = crate::mock_control::current_mock_request_scope().unwrap_or_else(|| {
            TenantKey::new(
                request.org_id.clone().unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
                request.project_id.clone(),
            )
        });

        let mut session_ids = Vec::new();

        // Create sessions for each agent instance
        for agent_config in &request.agents {
            for _instance in 0..agent_config.count {
                let session_id = uuid::Uuid::new_v4().to_string();
                let now = chrono::Utc::now();

                let session = Session {
                    id: session_id.clone(),
                    org_id: request.org_id.clone(),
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
                        snapshot_preference: request
                            .workspace
                            .as_ref()
                            .map(|workspace| workspace.snapshot_preference.clone())
                            .unwrap_or_default(),
                        // Honour the request's workspace_path so downstream
                        // endpoints (fs-snapshots, moments, seek) get an
                        // absolute path. Falling back to "/tmp/workspace"
                        // when unset breaks on Windows, where Rust's
                        // Path::is_absolute() rejects "/tmp/workspace" and
                        // /sessions/{id}/fs-snapshots 400s with
                        // "workspace path '/tmp/workspace' must be absolute".
                        mount_path: request
                            .workspace_path
                            .clone()
                            .unwrap_or_else(|| "/tmp/workspace".to_string()),
                        host: None,
                        devcontainer_details: None,
                    },
                    vcs: ah_rest_api_contract::VcsInfo {
                        repo_url: request.repo.url.as_ref().map(|u| u.to_string()),
                        branch: request.repo.branch.clone(),
                        commit: request.repo.commit.clone(),
                    },
                    sandbox: request.sandbox.clone(),
                    llm_provider: request.llm_provider.clone(),
                    status: ah_rest_api_contract::SessionStatus::Queued,
                    created_at: now,
                    updated_at: now,
                    started_at: None,
                    ended_at: None,
                    parent_session_ids: vec![],
                    continues_from: None,
                    forked_from: None,
                    agentfs_branch_id: None,
                    base_snapshot: None,
                    starting_point_selection: None,
                    starting_point_fallback_reason: None,
                    head_snapshot: None,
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
                tx.send(SessionEvent::status(SessionStatus::Queued, now_ms)).ok();

                // Add session and broadcaster to tenant state (single lock acquisition)
                {
                    let mut tenant = self.mock_state.get_or_create_tenant(tenant_key.clone());
                    tenant.add_session(session);
                    tenant.add_broadcaster(session_id.clone(), tx);
                }

                // Register session in global index for O(1) lookups
                self.mock_state.register_session(session_id.clone(), tenant_key.clone());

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
                logs: Vec::new(),
                events: Vec::new(),
                observed_timeline: None,
                fleet_assignment: None,
            }));
        }

        Ok(None)
    }

    async fn get_session_for_tenant(
        &self,
        session_id: &str,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Option<InternalSession>> {
        // Enforce tenant ownership exactly like the production stores: a session
        // is only visible to its owning tenant (the authenticated tenant in
        // MultiTenant mode). `allow_unscoped` (SingleUser mode) still admits
        // legacy/unscoped sessions via `session_matches_tenant`. Without this
        // filter the global-by-id lookup would let any authenticated tenant read
        // another tenant's session by id — a cross-tenant data leak.
        Ok(self.get_session(session_id).await?.filter(|session| {
            crate::models::session_matches_tenant(&session.session, org_id, allow_unscoped)
        }))
    }

    async fn insert_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
        _launch_params: Option<ah_local_db::TaskLaunchParamsRecord>,
    ) -> anyhow::Result<()> {
        let session_id = session.session.id.clone();
        let tenant_key = session
            .session
            .parent_session_ids
            .first()
            .and_then(|parent_id| self.mock_state.get_tenant_key_for_session(parent_id))
            .unwrap_or_else(|| {
                TenantKey::new(
                    session.session.org_id.clone().unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
                    session.session.project_id.clone(),
                )
            });

        let (tx, _) = broadcast::channel(128);
        for event in &session.events {
            let _ = tx.send(event.clone());
        }

        {
            let mut tenant = self.mock_state.get_or_create_tenant(tenant_key.clone());
            tenant.add_session(session.session);
            if let Some(task_id) = task_id {
                tenant.associate_session_with_task(session_id.clone(), task_id);
            }
            tenant.add_broadcaster(session_id.clone(), tx);
        }
        self.mock_state.register_session(session_id, tenant_key);
        Ok(())
    }

    async fn cache_persisted_session(
        &self,
        session: InternalSession,
        task_id: Option<String>,
    ) -> anyhow::Result<()> {
        self.insert_session(session, task_id, None).await
    }

    async fn associate_session_with_task(
        &self,
        session_id: &str,
        task_id: &str,
    ) -> anyhow::Result<()> {
        if let Some(tenant_key) = self.mock_state.get_tenant_key_for_session(session_id) {
            if let Some(mut tenant) = self.mock_state.get_tenant_mut(&tenant_key) {
                tenant.associate_session_with_task(session_id.to_string(), task_id.to_string());
            }
        }
        Ok(())
    }

    async fn update_session(
        &self,
        session_id: &str,
        session: &InternalSession,
    ) -> anyhow::Result<()> {
        // Every persisted write is a mutation, so stamp `updated_at` here: this
        // is the single choke point that all status transitions, workspace
        // metadata edits and executor progress updates funnel through.
        let mut stamped = session.clone();
        stamped.touch();
        let session = &stamped;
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
                )?;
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

        Ok(())
    }

    async fn list_sessions(&self, filters: &FilterQuery) -> anyhow::Result<Vec<Session>> {
        let tenant_key = self.extract_tenant_key(filters);

        if let Some(tenant) = self.mock_state.get_tenant(&tenant_key) {
            let status_filter = filters.status.as_deref();
            let task_filter = filters.task_id.as_deref();
            Ok(tenant
                .get_sessions(status_filter)
                .into_iter()
                .filter(|session| {
                    task_filter
                        .map(|task_id| tenant.task_id_for_session(&session.id) == Some(task_id))
                        .unwrap_or(true)
                })
                .collect())
        } else {
            Ok(Vec::new())
        }
    }

    async fn list_sessions_for_tenant(
        &self,
        filters: &FilterQuery,
        org_id: &str,
        allow_unscoped: bool,
    ) -> anyhow::Result<Vec<Session>> {
        // Scope selection depends on the deployment mode:
        //
        // * SingleUser (`allow_unscoped == true`, the mode the mock_server
        //   binary runs in): the tenant supplied by the request's URL query
        //   (FilterQuery.org_id) is the source of truth for test isolation —
        //   parallel Playwright tests each seed a distinct mock tenant via
        //   __mock__/state and expect THAT tenant's data back. The
        //   middleware-resolved `org_id` argument is always the default
        //   tenant (DEFAULT_TENANT_ID, the zero UUID) in this mode, so honouring
        //   it instead would collapse all tests into one tenant. We therefore
        //   prefer filters.org_id when present, falling back to the
        //   middleware-resolved value only when the URL has no org_id at all.
        //
        // * MultiTenant (`allow_unscoped == false`): the authenticated (JWT)
        //   tenant is authoritative. A client-supplied `?org_id=` must NEVER
        //   widen scope to another tenant, or a tenant could list another
        //   tenant's sessions simply by passing its id in the query string.
        let mut tenant_filters = filters.clone();
        let effective_tenant_id = if allow_unscoped {
            filters.org_id.as_deref().filter(|value| !value.is_empty()).unwrap_or(org_id)
        } else {
            org_id
        };
        tenant_filters.org_id = Some(effective_tenant_id.to_string());
        let sessions = self.list_sessions(&tenant_filters).await?;

        // NOTE: there is deliberately no default-tenant fallback here.
        //
        // This used to fold the ENTIRE default tenant into every scoped read,
        // because in SingleUser mode the hardened `create_task` handler stores
        // sessions under tenant zero regardless of the scope the caller asked
        // for, so a task round-trip would otherwise never list. But because the
        // fallback could not tell *whose* default-tenant sessions those were, it
        // made every parallel Playwright spec visible to every other: a spec
        // asserting on its own three seeded sessions received thirteen, the
        // extra ten belonging to the `complete-rest-*` specs running alongside
        // it, and which spec failed depended on timing.
        //
        // `create_session` now attributes each write to the scope the caller
        // actually requested (recovered from the URL query or request body
        // before the tenant middleware and `create_task` rewrite it — see
        // `mock_control::MOCK_REQUEST_SCOPE`), so a round-tripped task is found
        // in the scope that created it and no cross-scope fallback is needed.
        // `DeploymentMode::SingleUser`'s tenant-zero guarantee is untouched:
        // this is the mock store only, and nothing here widens a real read.
        Ok(sessions)
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        self.push_event(session_id, event)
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

    async fn get_session_events(&self, session_id: &str) -> anyhow::Result<Vec<SessionEvent>> {
        // Return stored events from the tenant state for historical retrieval.
        // This solves the race condition where fast-completing tasks broadcast
        // events before the SSE client can subscribe.
        if let Some(tenant_key) = self.mock_state.get_tenant_key_for_session(session_id) {
            if let Some(tenant) = self.mock_state.get_tenant(&tenant_key) {
                return Ok(tenant.get_events(session_id));
            }
        }
        Ok(Vec::new())
    }

    async fn subscribe_session_events(
        &self,
        session_id: &str,
    ) -> Option<broadcast::Receiver<SessionEvent>> {
        // O(1) lookup via session index, then subscribe to broadcaster
        let tenant_key = self.mock_state.get_tenant_key_for_session(session_id)?;
        let tenant = self.mock_state.get_tenant(&tenant_key)?;
        tenant.subscribe(session_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use chrono::Utc;
    use std::collections::HashMap;

    fn make_internal_session(session_id: &str) -> InternalSession {
        let now = Utc::now();
        InternalSession {
            session: Session {
                id: session_id.to_string(),
                org_id: Some(DEFAULT_TENANT_ID.to_string()),
                project_id: None,
                task: ah_rest_api_contract::TaskInfo {
                    prompt: format!("prompt for {session_id}"),
                    attachments: HashMap::new(),
                    labels: HashMap::new(),
                },
                agent: AgentChoice {
                    agent: AgentSoftwareBuild {
                        software: AgentSoftware::Claude,
                        version: "latest".to_string(),
                    },
                    model: "sonnet".to_string(),
                    count: 1,
                    settings: HashMap::new(),
                    display_name: None,
                    acp_stdio_launch_command: None,
                    tier: None,
                },
                runtime: ah_rest_api_contract::RuntimeConfig {
                    runtime_type: ah_rest_api_contract::RuntimeType::Local,
                    devcontainer_path: None,
                    resources: None,
                },
                workspace: ah_rest_api_contract::WorkspaceInfo {
                    snapshot_provider: "git".to_string(),
                    snapshot_preference: Vec::new(),
                    mount_path: "/tmp/workspace".to_string(),
                    host: None,
                    devcontainer_details: None,
                },
                vcs: ah_rest_api_contract::VcsInfo {
                    repo_url: None,
                    branch: None,
                    commit: None,
                },
                sandbox: None,
                llm_provider: None,
                status: SessionStatus::Queued,
                created_at: now,
                updated_at: now,
                started_at: None,
                ended_at: None,
                parent_session_ids: vec![],
                continues_from: None,
                forked_from: None,
                agentfs_branch_id: None,
                base_snapshot: None,
                starting_point_selection: None,
                starting_point_fallback_reason: None,
                head_snapshot: None,
                links: ah_rest_api_contract::SessionLinks {
                    self_link: format!("/api/v1/sessions/{session_id}"),
                    events: format!("/api/v1/sessions/{session_id}/events"),
                    logs: format!("/api/v1/sessions/{session_id}/logs"),
                },
            },
            logs: Vec::new(),
            events: Vec::new(),
            observed_timeline: None,
            fleet_assignment: None,
        }
    }

    fn task_filter(task_id: &str) -> FilterQuery {
        FilterQuery {
            status: None,
            agent: None,
            project_id: None,
            org_id: None,
            task_id: Some(task_id.to_string()),
            ..FilterQuery::default()
        }
    }

    async fn listed_ids(store: &MockControlSessionStore, filters: &FilterQuery) -> Vec<String> {
        let mut ids = store
            .list_sessions(filters)
            .await
            .expect("list sessions")
            .into_iter()
            .map(|session| session.id)
            .collect::<Vec<_>>();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn task_scoped_list_sessions_uses_inserted_task_id() {
        let store = MockControlSessionStore::new(MockControlState::new());

        store
            .insert_session(
                make_internal_session("session-one"),
                Some("task-one".to_string()),
                None,
            )
            .await
            .expect("insert session one");
        store
            .insert_session(
                make_internal_session("session-two"),
                Some("task-two".to_string()),
                None,
            )
            .await
            .expect("insert session two");

        assert_eq!(
            listed_ids(&store, &task_filter("task-one")).await,
            vec!["session-one"]
        );
        assert_eq!(
            listed_ids(&store, &task_filter("task-two")).await,
            vec!["session-two"]
        );
        assert!(listed_ids(&store, &task_filter("missing-task")).await.is_empty());
    }

    #[tokio::test]
    async fn task_scoped_list_sessions_uses_associated_task_id() {
        let store = MockControlSessionStore::new(MockControlState::new());

        store
            .insert_session(make_internal_session("session-one"), None, None)
            .await
            .expect("insert session one");
        store
            .insert_session(make_internal_session("session-two"), None, None)
            .await
            .expect("insert session two");

        store
            .associate_session_with_task("session-one", "task-one")
            .await
            .expect("associate session one");
        store
            .associate_session_with_task("session-two", "task-two")
            .await
            .expect("associate session two");

        assert_eq!(
            listed_ids(&store, &task_filter("task-one")).await,
            vec!["session-one"]
        );
        assert_eq!(
            listed_ids(&store, &task_filter("task-two")).await,
            vec!["session-two"]
        );
        assert!(listed_ids(&store, &task_filter("missing-task")).await.is_empty());
    }

    fn tenant_filter(org_id: &str, project_id: Option<&str>) -> FilterQuery {
        FilterQuery {
            status: None,
            agent: None,
            project_id: project_id.map(ToString::to_string),
            org_id: Some(org_id.to_string()),
            task_id: None,
            ..FilterQuery::default()
        }
    }

    #[tokio::test]
    async fn list_sessions_for_tenant_honors_explicit_mock_scope() {
        // SingleUser/Playwright scenario (`allow_unscoped = true`): the URL query
        // org_id is the source of truth for per-test isolation, while the
        // middleware-resolved tenant is the default tenant.
        let store = MockControlSessionStore::new(MockControlState::new());

        let default_session = make_internal_session("default-session");
        store
            .insert_session(default_session, None, None)
            .await
            .expect("insert default session");

        let mut tenant_session = make_internal_session("tenant-session");
        tenant_session.session.org_id = Some("tenant-e2e".to_string());
        tenant_session.session.project_id = Some("project-e2e".to_string());
        store
            .insert_session(tenant_session, None, None)
            .await
            .expect("insert tenant session");

        let sessions = store
            .list_sessions_for_tenant(
                &tenant_filter("tenant-e2e", Some("project-e2e")),
                DEFAULT_TENANT_ID,
                true,
            )
            .await
            .expect("list tenant-scoped sessions");

        assert_eq!(
            sessions.into_iter().map(|session| session.id).collect::<Vec<_>>(),
            vec!["tenant-session"]
        );
    }

    #[tokio::test]
    async fn list_sessions_for_tenant_scoped_mode_ignores_url_tenant() {
        // MultiTenant scenario (`allow_unscoped = false`): the authenticated
        // tenant is authoritative. A client passing another tenant's id in the
        // `?org_id=` query must NOT be able to list that tenant's sessions.
        let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
        let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
        let store = MockControlSessionStore::new(MockControlState::new());

        let mut session_a = make_internal_session("session-a");
        session_a.session.org_id = Some(tenant_a.to_string());
        store
            .insert_session(session_a, None, None)
            .await
            .expect("insert tenant A session");

        let mut session_b = make_internal_session("session-b");
        session_b.session.org_id = Some(tenant_b.to_string());
        store
            .insert_session(session_b, None, None)
            .await
            .expect("insert tenant B session");

        // Tenant B authenticates but spoofs tenant A's id in the query string.
        let sessions = store
            .list_sessions_for_tenant(&tenant_filter(tenant_a, None), tenant_b, false)
            .await
            .expect("list scoped sessions");

        assert_eq!(
            sessions.into_iter().map(|session| session.id).collect::<Vec<_>>(),
            vec!["session-b"],
            "scoped list must return only the authenticated tenant's sessions"
        );
    }

    #[tokio::test]
    async fn get_session_for_tenant_reads_mock_control_session_by_id() {
        // SingleUser scenario (`allow_unscoped = true`): a legacy/unscoped
        // session (non-UUID tenant) is readable by the default tenant.
        let store = MockControlSessionStore::new(MockControlState::new());
        let mut tenant_session = make_internal_session("tenant-session");
        tenant_session.session.org_id = Some("tenant-e2e".to_string());
        tenant_session.session.project_id = Some("project-e2e".to_string());
        store
            .insert_session(tenant_session, None, None)
            .await
            .expect("insert tenant session");

        let session = store
            .get_session_for_tenant("tenant-session", DEFAULT_TENANT_ID, true)
            .await
            .expect("get tenant session")
            .expect("session should be readable from mock control state");

        assert_eq!(session.session.id, "tenant-session");
    }

    #[tokio::test]
    async fn get_session_for_tenant_scoped_mode_rejects_cross_tenant() {
        // MultiTenant scenario (`allow_unscoped = false`): a session is only
        // visible to its owning tenant; another authenticated tenant must get
        // `None` (which the handlers translate to 404), never the session.
        let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
        let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
        let store = MockControlSessionStore::new(MockControlState::new());

        let mut session_a = make_internal_session("session-a");
        session_a.session.org_id = Some(tenant_a.to_string());
        store
            .insert_session(session_a, None, None)
            .await
            .expect("insert tenant A session");

        // Owning tenant can read it.
        assert!(
            store
                .get_session_for_tenant("session-a", tenant_a, false)
                .await
                .expect("owner get")
                .is_some(),
            "owning tenant must be able to read its own session"
        );

        // A different authenticated tenant must not.
        assert!(
            store
                .get_session_for_tenant("session-a", tenant_b, false)
                .await
                .expect("cross-tenant get")
                .is_none(),
            "cross-tenant get must not expose another tenant's session"
        );
    }
}
