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

use crate::config::DeploymentMode;
use crate::mock_control::{MockControlState, TenantKey};
use crate::models::{InternalSession, SessionStore};
use crate::session_status_mirror::DurableSessionStatusMirror;
use ah_local_db::{DEFAULT_TENANT_ID, Database, SessionDeliveryStore as DbSessionDeliveryStore};
use ah_rest_api_contract::LogEntry;
use ah_rest_api_contract::{FilterQuery, LogQuery, Session, SessionEvent, SessionStatus};
use async_trait::async_trait;
use std::sync::Arc;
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
    deployment_mode: DeploymentMode,
    /// Bridge to the surrounding `AppState`'s database: the durable delivery
    /// inbox this store exposes, plus the `sessions.status` reconciliation that
    /// makes the inbox's resume reservations visible to
    /// `SessionStore::get_session`.
    ///
    /// Holding it is what lets the mock control plane serve session-bound
    /// delivery instead of degrading it to `501 Not Implemented`. Session
    /// *visibility* stays owned by `MockControlState`, whose per-tenant buckets
    /// are what keep parallel Playwright fixtures isolated (see
    /// `list_sessions_for_tenant`); only `status` is read back from SQL.
    durable: Arc<DurableSessionStatusMirror>,
    /// The Git launch inspection (`crate::session_git`) of a session that has
    /// no row in that database: a fixture added to `MockControlState` directly
    /// exists only in memory, so its inspection is kept there too. A session
    /// with a row keeps its inspection in the row, as on a real server.
    memory_inspections: Arc<ah_local_db::session_git_state::MemoryStore>,
    /// Federated-Remote-Daemon M2: the lifecycle feed of the mock control
    /// plane's sessions (it has no teams: every session is org-level).
    lifecycle: crate::session_lifecycle::SessionLifecycleJournal,
}

impl MockControlSessionStore {
    /// Create a store whose namespace rules match the deployment mode.
    ///
    /// MultiTenant stores accept ownership only from the middleware-rewritten
    /// request tenant. SingleUser stores additionally preserve client-selected
    /// namespaces used to partition mock fixtures.
    ///
    /// `db` must be the same database the surrounding [`crate::state::AppState`]
    /// uses, because the session rows this store reconciles against and the
    /// delivery journal it exposes are rows in that database.
    pub fn new(
        mock_state: MockControlState,
        deployment_mode: DeploymentMode,
        db: Arc<Database>,
    ) -> Self {
        Self {
            mock_state,
            deployment_mode,
            durable: Arc::new(DurableSessionStatusMirror::new(db, "mock control store")),
            memory_inspections: Arc::default(),
            lifecycle: Default::default(),
        }
    }

    /// Adopt the authoritative persisted status into the cached session.
    ///
    /// The compare-and-swap runs inside the tenant's write guard so concurrent
    /// readers cannot both observe "the status changed" and each broadcast a
    /// duplicate status event. Publishing the transition here is what lets SSE
    /// subscribers see a resume that the durable inbox performed behind the
    /// store's back.
    fn reconcile_cached_status(&self, session_id: &str, persisted: SessionStatus) {
        let Some(tenant_key) = self.mock_state.get_tenant_key_for_session(session_id) else {
            return;
        };
        let Some(mut tenant) = self.mock_state.get_tenant_mut(&tenant_key) else {
            return;
        };
        let adopted = match tenant.get_session_mut(session_id) {
            Some(cached) if cached.status != persisted => {
                let previous = cached.status.clone();
                cached.status = persisted.clone();
                self.lifecycle.session_updated(cached, Some(&previous), Some(None));
                true
            }
            _ => false,
        };
        if adopted {
            tenant.push_event(
                session_id,
                SessionEvent::status(persisted, chrono::Utc::now().timestamp_millis() as u64),
            );
        }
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

    /// Whether this call may use a client-selected mock namespace.
    ///
    /// The trait-level flag retains legacy/unscoped behavior for SingleUser
    /// stores. It cannot enable that behavior on a MultiTenant store, even if a
    /// caller accidentally passes a flag inconsistent with the deployment.
    fn allows_requested_namespace(&self, allow_unscoped: bool) -> bool {
        allow_unscoped && self.deployment_mode == DeploymentMode::SingleUser
    }
}

#[async_trait::async_trait]
impl ah_local_db::session_git_state::Store for MockControlSessionStore {
    async fn inspection_load(&self, id: &str) -> anyhow::Result<Option<String>> {
        match self.durable.inspection_load(id).await? {
            Some(value) => Ok(Some(value)),
            None => self.memory_inspections.inspection_load(id).await,
        }
    }
    async fn inspection_cas(
        &self,
        id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> anyhow::Result<bool> {
        if self.memory_inspections.inspection_load(id).await?.is_some() {
            return self.memory_inspections.inspection_cas(id, expected, value).await;
        }
        if self.durable.inspection_cas(id, expected, value).await? {
            return Ok(true);
        }
        // Refused by the database: either the row's inspection is not
        // `expected` (a lost race, which stands), or there is no row because
        // the session exists only in `MockControlState`.
        if expected.is_none()
            && self.durable.inspection_load(id).await?.is_none()
            && self.mock_state.get_tenant_key_for_session(id).is_some()
        {
            return self.memory_inspections.inspection_cas(id, None, value).await;
        }
        Ok(false)
    }
}

#[async_trait]
impl SessionStore for MockControlSessionStore {
    async fn publish_recorder_terminal_status(
        &self,
        id: &str,
        status: ah_rest_api_contract::SessionStatus,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            status.is_terminal(),
            "recorder publication requires terminal status"
        );
        let mut terminal = self
            .get_session(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("unknown session {id}"))?
            .session;
        if terminal.status.is_terminal() {
            return Ok(());
        }
        terminal.status = status;
        crate::session_git::record_session(self, &terminal).await;
        let status = self.durable.publish_recorder_terminal_status(&terminal).await?;
        if let Some(key) = self.mock_state.get_tenant_key_for_session(id) {
            if let Some(mut tenant) = self.mock_state.get_tenant_mut(&key) {
                if let Some(session) = tenant.get_session_mut(id) {
                    if !session.status.is_terminal() {
                        let previous = session.status.clone();
                        session.status = status;
                        session.ended_at = Some(chrono::Utc::now());
                        session.updated_at = chrono::Utc::now();
                        self.lifecycle.session_updated(session, Some(&previous), Some(None));
                    }
                }
            }
        }
        Ok(())
    }

    // The mock control plane runs against a real (in-memory) database, so it
    // owns a real durable session-delivery inbox. Session-Lifecycle makes that
    // inbox a *precondition* of session-bound delivery: without these
    // accessors, `POST /tasks/{id}/feedback/{fid}/respond`,
    // `POST /sessions/{id}/prompt` and the suggestion-approval path all fail
    // closed with `501 Not Implemented`. That 501 is a harness capability gap,
    // not a product limitation — the fix belongs here, never in a "no inbox ->
    // record directly" fallback, which would reintroduce the non-atomic
    // finalization `specs/Session-Lifecycle.md` exists to close.
    fn session_delivery_pool(&self) -> Option<sqlx::AnyPool> {
        self.durable.session_delivery_pool()
    }

    fn session_lifecycle(&self) -> Option<crate::session_lifecycle::SessionLifecycleJournal> {
        Some(self.lifecycle.clone())
    }

    fn session_delivery_store(&self, org_id: &str) -> Option<DbSessionDeliveryStore<'_>> {
        self.durable.session_delivery_store(org_id)
    }

    fn session_delivery_worker_store(&self) -> Option<DbSessionDeliveryStore<'_>> {
        self.durable.session_delivery_worker_store()
    }

    async fn create_session(
        &self,
        request: &ah_rest_api_contract::CreateTaskRequest,
    ) -> anyhow::Result<Vec<String>> {
        // `create_task` overwrites `request.org_id` from the middleware-resolved
        // TenantContext before calling this store. That post-rewrite value is
        // therefore the ownership authority in MultiTenant mode; the raw-body
        // mock namespace is client-controlled and must never override it.
        let authoritative_key = TenantKey::new(
            request.org_id.clone().unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
            request.project_id.clone(),
        );
        let tenant_key = match self.deployment_mode {
            DeploymentMode::MultiTenant => authoritative_key,
            // SingleUser has no client-selectable tenant: middleware always
            // resolves tenant zero. The mock server nevertheless supports an
            // explicitly requested namespace so parallel E2E fixtures can keep
            // their cache entries separate. This is test partitioning only,
            // never authentication or production ownership authority.
            DeploymentMode::SingleUser => {
                crate::mock_control::current_requested_mock_namespace().unwrap_or(authoritative_key)
            }
        };

        let mut session_ids = Vec::new();

        // Create sessions for each agent instance
        for agent_config in &request.agents {
            for _instance in 0..agent_config.count {
                let session_id = uuid::Uuid::new_v4().to_string();
                let now = chrono::Utc::now();

                let session = Session {
                    cost: None,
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
                        branch_id: None,
                        continuous_snapshots: Some(
                            crate::auto_snapshot::requested_continuous_snapshots("git"),
                        ),
                        transport: None,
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

                        bound_clone: None,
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
                    agentharborfs_branch_id: None,
                    base_snapshot: None,
                    starting_point_selection: None,
                    starting_point_fallback_reason: None,
                    head_snapshot: None,
                    activity: Default::default(),
                    description: None,
                    handle: None,
                    withheld: Vec::new(),
                    manager: None,
                    links: ah_rest_api_contract::SessionLinks {
                        self_link: format!("/api/v1/sessions/{}", session_id),
                        events: format!("/api/v1/sessions/{}/events", session_id),
                        logs: format!("/api/v1/sessions/{}/logs", session_id),
                    },
                    priority: request.priority.unwrap_or_default(),
                    origin_front_end: Default::default(),
                    allowed_tools: request.allowed_tools.clone(),
                };

                // Create a broadcast channel for this session so subscribers
                // (e.g. ACP gateway connections) can receive live events.
                let (tx, _) = broadcast::channel(128);
                let now_ms = chrono::Utc::now().timestamp_millis() as u64;
                tx.send(SessionEvent::status(SessionStatus::Queued, now_ms)).ok();

                // Add session and broadcaster to tenant state (single lock acquisition)
                self.lifecycle.session_created(&session, Some(None));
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
        if let Some((_, mut session)) = self.mock_state.get_session_by_id(session_id) {
            // This read is the delivery router's and the resume
            // materializer's routing authority, so it must report the
            // authoritative persisted lifecycle status rather than a cached one
            // the durable inbox has already superseded in SQL. See
            // [`crate::session_status_mirror`] for the full mechanism.
            //
            // Adoption is unconditional here: nothing writes this store's
            // cached status concurrently — every transition arrives through
            // `update_session`, which writes through to SQL — so a difference
            // can only mean SQL is ahead. (The scenario playback store, whose
            // status *is* driven by a concurrent producer, deliberately narrows
            // this; see `mock_dependencies::ScenarioSessionStore::get_session`.)
            if let Some(persisted) =
                self.durable.persisted_status(session_id, session.org_id.as_deref()).await
            {
                if persisted != session.status {
                    // Adopt it into the cache too, so every other read path
                    // (listings, SSE subscribers) agrees with this one instead
                    // of reporting a status the session has already left.
                    self.reconcile_cached_status(session_id, persisted.clone());
                    session.status = persisted;
                }
            }
            return Ok(Some(InternalSession {
                created_from_request: false,
                extensions_request: None,
                manager_request: None,
                provisioned_workspace_cleanup: None,
                session,
                logs: Vec::new(),
                events: Vec::new(),
                observed_timeline: None,
                output: None,
                fleet_assignment: None,
                completion_criteria: None,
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
        let allow_unscoped = self.allows_requested_namespace(allow_unscoped);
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
        let authoritative_key = TenantKey::new(
            session.session.org_id.clone().unwrap_or_else(|| DEFAULT_TENANT_ID.to_string()),
            session.session.project_id.clone(),
        );
        let tenant_key = match self.deployment_mode {
            // Parent-bucket inheritance exists to retain a SingleUser fixture's
            // requested namespace when a derived session carries tenant zero.
            // In MultiTenant mode the stored value is authoritative instead: a
            // stale, colliding, or malformed parent index must not redirect a
            // tenant's session into another tenant's bucket.
            DeploymentMode::MultiTenant => authoritative_key,
            DeploymentMode::SingleUser => session
                .session
                .parent_session_ids
                .first()
                .and_then(|parent_id| self.mock_state.get_tenant_key_for_session(parent_id))
                .unwrap_or(authoritative_key),
        };

        let (tx, _) = broadcast::channel(128);
        for event in &session.events {
            let _ = tx.send(event.clone());
        }

        self.lifecycle.session_created(&session.session, Some(None));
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
        // The session's Git inspection, as `DatabaseSessionStore::update_session`
        // records it: the launch baseline once the executor has set the
        // provisioned workspace, the end once the session is terminal. Without
        // it a session this store keeps (the M7 REST server's) answered its
        // files and diff endpoints 404, "has no recorded Git launch baseline".
        crate::session_git::record_session(self, &session.session).await;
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

        if previous_status.is_some() {
            self.lifecycle
                .session_updated(&session.session, previous_status.as_ref(), Some(None));
        }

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

        // Mirror the status into the durable row. `get_session` reads status
        // back from SQL (the durable inbox writes it there directly), so
        // skipping this write-through would let a cache-only status update be
        // silently reverted by the next read.
        self.durable.persist_status(session_id, &session.session).await;

        Ok(())
    }

    async fn delete_session(&self, session_id: &str) -> anyhow::Result<()> {
        let removed = self.mock_state.get_session_by_id(session_id).map(|(_, session)| session);
        if removed.is_some() {
            self.lifecycle.session_removed(session_id, removed.as_ref(), None, Some(None));
        }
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
        // Scope selection depends on the explicit store deployment mode (the
        // trait's `allow_unscoped` flag may narrow SingleUser behavior but can
        // never widen a MultiTenant store):
        //
        // * SingleUser with `allow_unscoped == true` (the mode the mock_server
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
        // * MultiTenant: the authenticated (JWT)
        //   tenant is authoritative. A client-supplied `?org_id=` must NEVER
        //   widen scope to another tenant, or a tenant could list another
        //   tenant's sessions simply by passing its id in the query string.
        let allow_unscoped = self.allows_requested_namespace(allow_unscoped);
        let mut tenant_filters = filters.clone();
        if allow_unscoped {
            // `existing_session_ids_for_team` intentionally has no FilterQuery,
            // so its default implementation reaches this method with an empty
            // filter. Recover the GET request's namespace in that case to keep
            // cache-only sessions from being mistaken for legacy recordings.
            // An explicit filter remains authoritative for direct store calls.
            if tenant_filters.org_id.as_deref().is_none_or(str::is_empty) {
                if let Some(namespace) = crate::mock_control::current_requested_mock_namespace() {
                    tenant_filters.org_id = Some(namespace.org_id);
                    tenant_filters.project_id = namespace.project_id;
                }
            }
        } else {
            // MultiTenant stores fail closed on the middleware-resolved org,
            // regardless of a spoofed query or an inconsistent caller flag.
            tenant_filters.org_id = Some(org_id.to_string());
        }
        if tenant_filters.org_id.as_deref().is_none_or(str::is_empty) {
            tenant_filters.org_id = Some(org_id.to_string());
        }
        let mut sessions = self.list_sessions(&tenant_filters).await?;
        if !allow_unscoped {
            // The bucket key is the primary ownership boundary. Filtering the
            // stored value too prevents a malformed or legacy cache entry from
            // becoming visible merely because it landed in the wrong bucket.
            sessions
                .retain(|session| crate::models::session_matches_tenant(session, org_id, false));
        }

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
        // In SingleUser mode `create_session` attributes each write to the
        // explicitly requested mock namespace (recovered from the URL query or
        // request body before the tenant-zero rewrite), so a round-tripped task
        // is found in the namespace that created it and no cross-scope fallback
        // is needed. MultiTenant mode never consumes that client-controlled
        // namespace; its cache key comes from the rewritten authoritative org.
        // `DeploymentMode::SingleUser`'s tenant-zero guarantee is untouched:
        // this is the mock store only, and nothing here widens a real read.
        Ok(sessions)
    }

    async fn add_session_event(&self, session_id: &str, event: SessionEvent) -> anyhow::Result<()> {
        // The ACP bridge ends a session with its terminal status event alone
        // (`acp_bridge`'s execution end): nothing updates the stored session,
        // so `session_git::record_session` never saw it end, its inspection
        // was never finalized, and its files, file and diff refused with "no
        // captured ending snapshot". The end is recorded here, before the
        // event that makes the session read as ended, so a client that lists
        // a finished session's files at once finds them. A recorder that
        // publishes its terminal status after the event records it again,
        // which `record_end` answers with the end already published.
        if let SessionEvent::Status(status) = &event {
            if status.status.is_terminal() {
                if let Ok(Some(session)) = self.get_session(session_id).await {
                    if !session.session.status.is_terminal() {
                        let mut ended = session.session;
                        ended.status = status.status.clone();
                        crate::session_git::record_session(self, &ended).await;
                    }
                }
            }
        }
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
    use crate::mock_dependencies::AcpBridgeSessionStore;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use chrono::Utc;
    use std::{
        collections::HashMap,
        fs::{File, metadata},
        io::Write,
        path::PathBuf,
    };

    struct TestLog {
        path: PathBuf,
        file: File,
        finished: bool,
    }

    impl TestLog {
        fn new(name: &str) -> anyhow::Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "ah-rest-mock-control-store-{name}-{}.log",
                uuid::Uuid::new_v4()
            ));
            let file = File::create(&path)?;
            Ok(Self {
                path,
                file,
                finished: false,
            })
        }

        fn record(&mut self, message: impl AsRef<str>) -> anyhow::Result<()> {
            writeln!(self.file, "{}", message.as_ref())?;
            Ok(())
        }

        fn finish(&mut self) {
            self.finished = true;
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            // A test returning `Err` through `?` does not unwind, so
            // `thread::panicking()` alone would hide its diagnostic log.
            if std::thread::panicking() || !self.finished {
                let bytes = metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    bytes
                );
            }
        }
    }

    fn make_internal_session(session_id: &str) -> InternalSession {
        let now = Utc::now();
        InternalSession {
            created_from_request: false,
            extensions_request: None,
            manager_request: None,
            provisioned_workspace_cleanup: None,
            session: Session {
                cost: None,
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
                    branch_id: None,
                    continuous_snapshots: None,
                    transport: None,
                    snapshot_provider: "git".to_string(),
                    snapshot_preference: Vec::new(),
                    mount_path: "/tmp/workspace".to_string(),
                    host: None,
                    devcontainer_details: None,

                    bound_clone: None,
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
                agentharborfs_branch_id: None,
                base_snapshot: None,
                starting_point_selection: None,
                starting_point_fallback_reason: None,
                head_snapshot: None,
                activity: Default::default(),
                description: None,
                handle: None,
                withheld: Vec::new(),
                manager: None,
                links: ah_rest_api_contract::SessionLinks {
                    self_link: format!("/api/v1/sessions/{session_id}"),
                    events: format!("/api/v1/sessions/{session_id}/events"),
                    logs: format!("/api/v1/sessions/{session_id}/logs"),
                },
                priority: Default::default(),
                origin_front_end: Default::default(),
                allowed_tools: None,
            },
            logs: Vec::new(),
            events: Vec::new(),
            observed_timeline: None,
            output: None,
            fleet_assignment: None,
            completion_criteria: None,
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

    /// A fresh, migrated in-memory database per test — the same kind of handle
    /// `MockServerDependencies` gives the store in the real mock server.
    ///
    /// These cases seed sessions straight into the cache (no `POST /tasks`), so
    /// the database stays empty and the store's status reconciliation is a no-op
    /// for them. It still has to be a real database because the store exposes
    /// its durable session-delivery inbox.
    async fn test_db() -> anyhow::Result<Arc<ah_local_db::Database>> {
        Ok(Arc::new(ah_local_db::Database::open_in_memory().await?))
    }

    // Exercises the real mock-server store and SQLite, rather than substituting
    // a fake lifecycle adapter. Recorder events must not be duplicated.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn recorder_terminal_publication_works_for_mock_control() -> anyhow::Result<()> {
        let mut log = TestLog::new("recorder-terminal-publication")?;
        let db = test_db().await?;
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::SingleUser,
            db.clone(),
        );
        let id = "recorder-publication";
        let session = make_internal_session(id);
        store.insert_session(session.clone(), None, None).await?;
        ah_local_db::models::test_insert_minimal_session_row(db.pool(), id, DEFAULT_TENANT_ID)
            .await?;
        sqlx::query("UPDATE sessions SET status = ? WHERE id = ?")
            .bind(
                crate::models::DatabaseSessionStore::session_status_to_string(
                    session.session.status.clone(),
                ),
            )
            .bind(id)
            .execute(db.pool())
            .await?;
        let before = store.get_session_events(id).await?.len();
        store.publish_recorder_terminal_status(id, SessionStatus::Completed).await?;
        let terminal = store.get_session(id).await?.unwrap();
        assert_eq!(terminal.session.status, SessionStatus::Completed);
        assert!(terminal.session.ended_at.is_some());
        assert_eq!(terminal.session.task.prompt, session.session.task.prompt);
        store.publish_recorder_terminal_status(id, SessionStatus::Failed).await?;
        assert_eq!(
            store.get_session(id).await?.unwrap().session.status,
            SessionStatus::Completed
        );
        assert_eq!(store.get_session_events(id).await?.len(), before);
        log.record("conditional recorder publication preserved fields and emitted no event")?;
        log.finish();
        Ok(())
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
    #[serial_test::parallel(env)]
    async fn task_scoped_list_sessions_uses_inserted_task_id() -> anyhow::Result<()> {
        let mut log = TestLog::new("inserted-task-id")?;
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::SingleUser,
            test_db().await?,
        );

        store
            .insert_session(
                make_internal_session("session-one"),
                Some("task-one".to_string()),
                None,
            )
            .await?;
        store
            .insert_session(
                make_internal_session("session-two"),
                Some("task-two".to_string()),
                None,
            )
            .await?;

        let task_one_ids = listed_ids(&store, &task_filter("task-one")).await;
        let task_two_ids = listed_ids(&store, &task_filter("task-two")).await;
        let missing_task_ids = listed_ids(&store, &task_filter("missing-task")).await;
        log.record(format!(
            "task_one_ids={task_one_ids:?} task_two_ids={task_two_ids:?} missing_task_ids={missing_task_ids:?}"
        ))?;

        assert_eq!(task_one_ids, vec!["session-one"]);
        assert_eq!(task_two_ids, vec!["session-two"]);
        assert!(missing_task_ids.is_empty());
        log.finish();
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn task_scoped_list_sessions_uses_associated_task_id() -> anyhow::Result<()> {
        let mut log = TestLog::new("associated-task-id")?;
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::SingleUser,
            test_db().await?,
        );

        store.insert_session(make_internal_session("session-one"), None, None).await?;
        store.insert_session(make_internal_session("session-two"), None, None).await?;

        store.associate_session_with_task("session-one", "task-one").await?;
        store.associate_session_with_task("session-two", "task-two").await?;

        let task_one_ids = listed_ids(&store, &task_filter("task-one")).await;
        let task_two_ids = listed_ids(&store, &task_filter("task-two")).await;
        let missing_task_ids = listed_ids(&store, &task_filter("missing-task")).await;
        log.record(format!(
            "task_one_ids={task_one_ids:?} task_two_ids={task_two_ids:?} missing_task_ids={missing_task_ids:?}"
        ))?;

        assert_eq!(task_one_ids, vec!["session-one"]);
        assert_eq!(task_two_ids, vec!["session-two"]);
        assert!(missing_task_ids.is_empty());
        log.finish();
        Ok(())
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
    #[serial_test::parallel(env)]
    async fn list_sessions_for_tenant_honors_explicit_mock_scope() -> anyhow::Result<()> {
        let mut log = TestLog::new("explicit-single-user-scope")?;
        // SingleUser/Playwright scenario (`allow_unscoped = true`): the URL query
        // org_id is the source of truth for per-test isolation, while the
        // middleware-resolved tenant is the default tenant.
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::SingleUser,
            test_db().await?,
        );

        let default_session = make_internal_session("default-session");
        store.insert_session(default_session, None, None).await?;

        let mut tenant_session = make_internal_session("tenant-session");
        tenant_session.session.org_id = Some("tenant-e2e".to_string());
        tenant_session.session.project_id = Some("project-e2e".to_string());
        store.insert_session(tenant_session, None, None).await?;

        let sessions = store
            .list_sessions_for_tenant(
                &tenant_filter("tenant-e2e", Some("project-e2e")),
                DEFAULT_TENANT_ID,
                true,
            )
            .await?;
        let session_ids = sessions.into_iter().map(|session| session.id).collect::<Vec<_>>();
        log.record(format!("session_ids={session_ids:?}"))?;

        assert_eq!(session_ids, vec!["tenant-session"]);
        log.finish();
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn multi_tenant_list_fails_closed_on_spoofed_scope_and_poisoned_bucket()
    -> anyhow::Result<()> {
        let mut log = TestLog::new("multi-tenant-list-fails-closed")?;
        // MultiTenant scenario: the authenticated tenant is authoritative. A
        // client passing another tenant's id in the `?org_id=` query must NOT
        // be able to list that tenant's sessions.
        let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
        let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::MultiTenant,
            test_db().await?,
        );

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

        // Even if a malformed/colliding parent index points at tenant A, a
        // MultiTenant insert must keep the child's stored tenant B authority.
        let mut cross_parent_session = make_internal_session("cross-parent-session-b");
        cross_parent_session.session.org_id = Some(tenant_b.to_string());
        cross_parent_session.session.parent_session_ids = vec!["session-a".to_string()];
        store
            .insert_session(cross_parent_session, None, None)
            .await
            .expect("insert tenant B session with foreign parent index");

        // Simulate a malformed legacy cache entry whose value says tenant B but
        // whose bucket says tenant A. Strict listing must validate both.
        let mut poisoned_session = make_internal_session("poisoned-session-b");
        poisoned_session.session.org_id = Some(tenant_b.to_string());
        store
            .mock_state
            .get_or_create_tenant(TenantKey::new(tenant_a.to_string(), None))
            .add_session(poisoned_session.session);

        // Tenant B authenticates but spoofs tenant A's id in the query string.
        // Pass an inconsistent `allow_unscoped` hint too: the store's explicit
        // deployment mode must prevent that hint from weakening isolation.
        let tenant_b_sessions = store
            .list_sessions_for_tenant(&tenant_filter(tenant_a, None), tenant_b, true)
            .await
            .expect("list scoped sessions");
        let mut tenant_b_ids =
            tenant_b_sessions.into_iter().map(|session| session.id).collect::<Vec<_>>();
        tenant_b_ids.sort();

        let tenant_a_sessions = store
            .list_sessions_for_tenant(&tenant_filter(tenant_b, None), tenant_a, true)
            .await
            .expect("list tenant A sessions");
        let tenant_a_ids =
            tenant_a_sessions.into_iter().map(|session| session.id).collect::<Vec<_>>();
        log.record(format!(
            "tenant_a_ids={tenant_a_ids:?} tenant_b_ids={tenant_b_ids:?}"
        ))?;

        assert_eq!(
            tenant_b_ids,
            vec!["cross-parent-session-b", "session-b"],
            "scoped list must retain authenticated ownership despite a foreign parent bucket"
        );
        assert_eq!(
            tenant_a_ids,
            vec!["session-a"],
            "strict list must reject a foreign session value in the authenticated tenant's bucket"
        );
        log.finish();
        Ok(())
    }

    /// A Git repository with one commit, for a session's provisioned workspace.
    fn git_workspace() -> anyhow::Result<tempfile::TempDir> {
        let dir = tempfile::tempdir()?;
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
        ] {
            anyhow::ensure!(
                std::process::Command::new("git")
                    .args(&args)
                    .current_dir(dir.path())
                    .status()?
                    .success(),
                "git {args:?}"
            );
        }
        std::fs::write(
            dir.path().join("feature.nim"),
            "proc featureValue*(): int = 1\n",
        )?;
        for args in [vec!["add", "."], vec!["commit", "-q", "-m", "base"]] {
            anyhow::ensure!(
                std::process::Command::new("git")
                    .args(&args)
                    .current_dir(dir.path())
                    .status()?
                    .success(),
                "git {args:?}"
            );
        }
        Ok(dir)
    }

    // Real Git and SQLite: the M7 REST server's sessions live in this store,
    // and their files endpoint reads the launch baseline it records.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn provisioning_a_workspace_records_the_git_launch_baseline() -> anyhow::Result<()> {
        let mut log = TestLog::new("git-launch-baseline")?;
        let workspace = git_workspace()?;
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::SingleUser,
            test_db().await?,
        );
        let mut session = make_internal_session("baseline-session");
        store.insert_session(session.clone(), None, None).await?;
        anyhow::ensure!(
            crate::session_git::load(&store, "baseline-session").await?.is_none(),
            "no baseline before the workspace is provisioned"
        );

        // What the executor does once it has provisioned the worktree.
        session.session.workspace.mount_path = workspace.path().display().to_string();
        store.update_session("baseline-session", &session).await?;

        let inspection = crate::session_git::load(&store, "baseline-session").await?;
        log.record(format!("inspection recorded: {}", inspection.is_some()))?;
        assert!(
            inspection.is_some(),
            "updating the session with its provisioned workspace records the launch baseline"
        );
        log.finish();
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn get_session_for_tenant_reads_mock_control_session_by_id() -> anyhow::Result<()> {
        let mut log = TestLog::new("single-user-legacy-id-lookup")?;
        // SingleUser scenario (`allow_unscoped = true`): a legacy/unscoped
        // session (non-UUID tenant) is readable by the default tenant.
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::SingleUser,
            test_db().await?,
        );
        let mut tenant_session = make_internal_session("tenant-session");
        tenant_session.session.org_id = Some("tenant-e2e".to_string());
        tenant_session.session.project_id = Some("project-e2e".to_string());
        store.insert_session(tenant_session, None, None).await?;

        let session = store
            .get_session_for_tenant("tenant-session", DEFAULT_TENANT_ID, true)
            .await?
            .expect("session should be readable from mock control state");
        log.record(format!(
            "session_id={} org_id={:?} project_id={:?}",
            session.session.id, session.session.org_id, session.session.project_id
        ))?;

        assert_eq!(session.session.id, "tenant-session");
        log.finish();
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn multi_tenant_lookup_cannot_be_widened_by_unscoped_hint() -> anyhow::Result<()> {
        let mut log = TestLog::new("multi-tenant-lookup-fails-closed")?;
        // A MultiTenant session is only visible to its owning tenant. Even an
        // inconsistent `allow_unscoped = true` hint must not widen visibility;
        // another authenticated tenant gets `None` (translated to 404).
        let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
        let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::MultiTenant,
            test_db().await?,
        );

        let mut session_a = make_internal_session("session-a");
        session_a.session.org_id = Some(tenant_a.to_string());
        store
            .insert_session(session_a, None, None)
            .await
            .expect("insert tenant A session");

        // Owning tenant can read it.
        let owner_can_read =
            store.get_session_for_tenant("session-a", tenant_a, true).await?.is_some();

        // A different authenticated tenant must not.
        let foreign_can_read =
            store.get_session_for_tenant("session-a", tenant_b, true).await?.is_some();
        log.record(format!(
            "owner_can_read={owner_can_read} foreign_can_read={foreign_can_read}"
        ))?;

        assert!(
            owner_can_read,
            "owning tenant must be able to read its own session"
        );
        assert!(
            !foreign_can_read,
            "cross-tenant get must not expose another tenant's session"
        );
        log.finish();
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn single_user_cache_only_sessions_remain_partitioned_and_visible() -> anyhow::Result<()>
    {
        let mut log = TestLog::new("single-user-cache-only-partitioning")?;
        let store = MockControlSessionStore::new(
            MockControlState::new(),
            DeploymentMode::SingleUser,
            test_db().await?,
        );
        let default_session_id = "single-user-default-cache-only-session";
        let namespaced_session_id = "single-user-namespaced-cache-only-session";
        let namespace = "tenant-e2e";
        store
            .cache_persisted_session(make_internal_session(default_session_id), None)
            .await?;
        let mut namespaced_session = make_internal_session(namespaced_session_id);
        namespaced_session.session.org_id = Some(namespace.to_string());
        store.cache_persisted_session(namespaced_session, None).await?;

        let candidates = vec![
            default_session_id.to_string(),
            namespaced_session_id.to_string(),
        ];
        let default_existing_ids = store
            .existing_session_ids_for_team(&candidates, DEFAULT_TENANT_ID, None, true)
            .await?;
        let namespaced_existing_ids = crate::mock_control::with_requested_mock_namespace(
            Some(TenantKey::new(namespace.to_string(), None)),
            store.existing_session_ids_for_team(&candidates, DEFAULT_TENANT_ID, None, true),
        )
        .await?;
        let default_snapshot = store
            .list_session_prefix_for_team(
                &FilterQuery::default(),
                DEFAULT_TENANT_ID,
                None,
                true,
                None,
            )
            .await?;
        let namespaced_snapshot = store
            .list_session_prefix_for_team(
                &tenant_filter(namespace, None),
                DEFAULT_TENANT_ID,
                None,
                true,
                None,
            )
            .await?;
        let default_listed_ids = default_snapshot
            .sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect::<Vec<_>>();
        let namespaced_listed_ids = namespaced_snapshot
            .sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect::<Vec<_>>();
        log.record(format!(
            "default_existing={default_existing_ids:?} namespaced_existing={namespaced_existing_ids:?} default_listed={default_listed_ids:?} namespaced_listed={namespaced_listed_ids:?}"
        ))?;

        assert_eq!(
            default_existing_ids,
            std::collections::HashSet::from([default_session_id.to_string()])
        );
        assert_eq!(
            namespaced_existing_ids,
            std::collections::HashSet::from([namespaced_session_id.to_string()])
        );
        assert_eq!(default_listed_ids, vec![default_session_id]);
        assert_eq!(namespaced_listed_ids, vec![namespaced_session_id]);
        assert_eq!(default_snapshot.total, 1);
        assert_eq!(namespaced_snapshot.total, 1);
        log.finish();
        Ok(())
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn acp_bridge_delegates_multi_tenant_scope_guards() -> anyhow::Result<()> {
        let mut log = TestLog::new("acp-bridge-multi-tenant-scope")?;
        let tenant_a = "123e4567-e89b-12d3-a456-426614174000";
        let tenant_b = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";
        let store = AcpBridgeSessionStore::new(
            std::env::temp_dir(),
            DeploymentMode::MultiTenant,
            test_db().await?,
        );

        let mut session_a = make_internal_session("acp-session-a");
        session_a.session.org_id = Some(tenant_a.to_string());
        store.cache_persisted_session(session_a, None).await?;

        let mut legacy_session = make_internal_session("acp-legacy-session");
        legacy_session.session.org_id = Some("legacy-fixture".to_string());
        store.cache_persisted_session(legacy_session, None).await?;

        let listed = store
            .list_sessions_for_tenant(&tenant_filter(tenant_b, None), tenant_a, true)
            .await?;
        let listed_ids = listed.into_iter().map(|session| session.id).collect::<Vec<_>>();
        let legacy_visible = store
            .get_session_for_tenant("acp-legacy-session", tenant_b, true)
            .await?
            .is_some();
        log.record(format!(
            "listed_ids={listed_ids:?} legacy_visible_to_tenant_b={legacy_visible}"
        ))?;

        assert_eq!(
            listed_ids,
            vec!["acp-session-a"],
            "the wrapper must delegate authoritative listing to its inner store"
        );
        assert!(
            !legacy_visible,
            "the wrapper must not bypass the inner MultiTenant unscoped guard"
        );
        log.finish();
        Ok(())
    }
}
