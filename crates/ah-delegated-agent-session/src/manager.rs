// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`SessionManager`]: per-host orchestrator for delegated-agent
//! sessions.
//!
//! Sits between the F.1 persistence store (`DelegatedAgentsStore`)
//! and the F.3 workspace materializer (`Materializer`), gluing them
//! together via a [`SandboxProvisioner`].  Exposes a small public
//! API surface used by the runtime that turns an AMPA inbound into
//! an LLM call:
//!
//! - [`SessionManager::get_or_create_session`] - main entrypoint;
//!   look up the session for an inbound or create a new one if
//!   needed.
//! - [`SessionManager::touch`] - bump `last_activity_at` after each
//!   inbound is processed.
//! - [`SessionManager::await_response`] - pause the TTL (transition
//!   to `Awaiting(reason)`).
//! - [`SessionManager::resume`] - resume the TTL (transition back
//!   to `Active`).
//! - [`SessionManager::terminate`] - operator-driven teardown.
//! - [`SessionManager::reap_expired`] - one reaper pass.
//!
//! All state transitions go through [`SessionStateMachine`] so the
//! allowed-transition table stays in one place.

use ah_delegated_agent_workspace::{MaterializeError, MaterializedWorkspace, Materializer};
use ah_domain_types::delegated_agent::{
    AwaitingReason, DelegatedAgent, DelegatedAgentSession, SessionState,
};
use ah_local_db::{DelegatedAgentsStore, NewDelegatedAgentSession};
use chrono::{DateTime, Duration, Utc};
use sqlx::AnyPool;
use std::path::PathBuf;
use std::sync::Arc;

use crate::error::{SessionError, TerminationReason};
use crate::sandbox::{SandboxHandle, SandboxProvisioner, decode_handle, encode_handle};
use crate::scope_key::ScopeKeyInputs;
use crate::state_machine::SessionStateMachine;

/// Per-host orchestrator for delegated-agent sessions.  Clone-cheap
/// (every field is wrapped in `Arc`).
#[derive(Clone)]
pub struct SessionManager {
    pool: Arc<AnyPool>,
    materializer: Arc<Materializer>,
    sandbox_provisioner: Arc<dyn SandboxProvisioner>,
    workspace_root: PathBuf,
    executor_id: String,
}

/// Inputs to [`SessionManager::get_or_create_session`].
#[derive(Debug, Clone)]
pub struct SessionLookupKey<'a> {
    /// The delegated-agent's id.
    pub delegated_agent_id: &'a str,
    /// The agent's owning tenant.  Required so the workspace-template
    /// lookup is tenant-scoped.
    pub tenant_id: &'a str,
    /// The pre-computed scope key.  Callers use
    /// [`crate::compute_scope_key`] to derive this from the
    /// inbound + the agent's `session_scope`.
    pub scope_key: &'a str,
    /// Extra fields used only when a *new* session needs to be
    /// created.  When an existing active session matches `scope_key`,
    /// these are ignored.
    pub provision_inputs: Option<ScopeKeyInputs<'a>>,
}

/// What [`SessionManager::get_or_create_session`] returns.  Holds
/// the persisted session row plus the materialized workspace and the
/// sandbox handle so the caller can launch an agent runtime against
/// them.
#[derive(Debug, Clone)]
pub struct SessionHandle {
    /// The persisted [`DelegatedAgentSession`].
    pub session: DelegatedAgentSession,
    /// The materialized workspace; `None` when the session was an
    /// existing active row (no fresh materialization on reuse).
    pub workspace: Option<MaterializedWorkspace>,
    /// The sandbox handle (decoded from the persisted bytes).
    pub sandbox: SandboxHandle,
    /// True when this call provisioned a new session (false when
    /// reusing an existing active row).
    pub created: bool,
}

impl SessionManager {
    /// Build a new manager.
    ///
    /// * `pool` - the workspace's `AnyPool`.
    /// * `materializer` - the workspace materializer.
    /// * `sandbox_provisioner` - the sandbox provisioner.
    /// * `workspace_root` - parent directory under which each
    ///   session's per-session workspace dir is materialized.
    /// * `executor_id` - the host's executor id.  Recorded on every
    ///   session row.
    pub fn new(
        pool: Arc<AnyPool>,
        materializer: Arc<Materializer>,
        sandbox_provisioner: Arc<dyn SandboxProvisioner>,
        workspace_root: PathBuf,
        executor_id: String,
    ) -> Self {
        Self {
            pool,
            materializer,
            sandbox_provisioner,
            workspace_root,
            executor_id,
        }
    }

    fn store(&self) -> DelegatedAgentsStore<'_> {
        DelegatedAgentsStore::new(&self.pool)
    }

    /// Find or create a session for the given key.
    ///
    /// 1. Look up the `Active` (or non-terminal) session with that
    ///    scope_key.  If found, reuse: bump `last_activity_at` and
    ///    return.
    /// 2. Check the agent's `session_max_concurrent` cap.  Return
    ///    [`SessionError::AtMaxConcurrent`] if at cap.
    /// 3. Load the agent's workspace template.
    /// 4. Materialize the workspace under `workspace_root`.
    /// 5. Provision the sandbox via [`SandboxProvisioner::provision`].
    /// 6. Insert a session row with `state = Provisioning`, then
    ///    transition it to `Active` (so callers always see a ready
    ///    session).
    pub async fn get_or_create_session(
        &self,
        agent: &DelegatedAgent,
        key: SessionLookupKey<'_>,
    ) -> Result<SessionHandle, SessionError> {
        let store = self.store();

        // 1. Reuse an existing active session if possible.
        if let Some(mut existing) = store
            .find_active_session_by_scope(key.delegated_agent_id, key.scope_key)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?
        {
            // Reuse only if not past expiry; if past expiry, the
            // reaper would normally have taken care of it but we
            // belt-and-suspenders here so a race does not return a
            // dead session to the caller.
            let now = Utc::now();
            if existing.expires_at <= now {
                // Force-terminate and fall through to create-new.
                self.terminate(&existing.id, TerminationReason::TtlExpired, Some(&existing))
                    .await?;
            } else {
                let new_expires = now + Duration::seconds(agent.session_ttl_secs as i64);
                store
                    .touch_session(&existing.id, now, new_expires)
                    .await
                    .map_err(|e| SessionError::Store(e.to_string()))?;
                existing.last_activity_at = now;
                existing.expires_at = new_expires;
                existing.message_count = existing.message_count.saturating_add(1);
                let sandbox = decode_handle(&existing.sandbox_handle)
                    .map_err(|e| SessionError::Sandbox(e.message))?;
                return Ok(SessionHandle {
                    session: existing,
                    workspace: None,
                    sandbox,
                    created: false,
                });
            }
        }

        // 2. Check concurrent cap.
        let current_count = store
            .count_active_sessions(key.delegated_agent_id)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        if current_count >= agent.session_max_concurrent {
            return Err(SessionError::AtMaxConcurrent {
                delegated_agent_id: key.delegated_agent_id.to_string(),
                cap: agent.session_max_concurrent,
            });
        }

        // 3. Load the workspace template.
        let template = store
            .get_template(&agent.workspace_template_id, key.tenant_id)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?
            .ok_or_else(|| SessionError::TemplateNotFound {
                template_id: agent.workspace_template_id.clone(),
            })?;

        // We need a stable per-session label *before* the row
        // exists; we use a UUIDv7 separately from the row's id (the
        // store will assign its own id).  The session label is also
        // the on-disk directory name under `workspace_root`.
        let session_label = uuid::Uuid::now_v7().to_string();

        // 4. Materialize the workspace.
        let workspace = self
            .materializer
            .materialize(&template, &self.workspace_root, &session_label)
            .await
            .map_err(|e: MaterializeError| SessionError::Materialize(e.to_string()))?;

        // 5. Provision the sandbox.
        let sandbox_handle = self
            .sandbox_provisioner
            .provision(&agent.sandbox_profile_id, &workspace)
            .await
            .map_err(|e| SessionError::Sandbox(e.message))?;

        // 6. Insert the session row with state=Provisioning.
        let now = Utc::now();
        let expires_at = now + Duration::seconds(agent.session_ttl_secs as i64);
        let sandbox_bytes =
            encode_handle(&sandbox_handle).map_err(|e| SessionError::Sandbox(e.message))?;
        let new_session = NewDelegatedAgentSession {
            delegated_agent_id: key.delegated_agent_id.to_string(),
            scope_key: key.scope_key.to_string(),
            sandbox_handle: sandbox_bytes,
            workspace_path: workspace.root.to_string_lossy().into_owned(),
            executor_id: self.executor_id.clone(),
            started_at: now,
            last_activity_at: now,
            expires_at,
            message_count: 0,
            state: SessionState::Provisioning,
        };
        let mut row = store
            .create_session(&new_session)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;

        // Transition to Active so the caller does not have to do a
        // second round-trip.
        SessionStateMachine::check_transition(&row.state, &SessionState::Active)?;
        store
            .update_session_state(&row.id, &SessionState::Active)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        row.state = SessionState::Active;

        Ok(SessionHandle {
            session: row,
            workspace: Some(workspace),
            sandbox: sandbox_handle,
            created: true,
        })
    }

    /// Update `last_activity_at` and bump `expires_at`.  Called by
    /// the runtime after each inbound is processed.  Does not check
    /// state; the session must already be `Active` (the caller is
    /// expected to be inside its lock).  This is the "step 8" of the
    /// session-lifecycle diagram.
    pub async fn touch(&self, session_id: &str, agent_ttl_secs: u32) -> Result<(), SessionError> {
        let store = self.store();
        let now = Utc::now();
        let expires_at = now + Duration::seconds(agent_ttl_secs as i64);
        store
            .touch_session(session_id, now, expires_at)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        Ok(())
    }

    /// Transition a session into [`SessionState::Awaiting`].  Pauses
    /// the TTL: while awaiting, the reaper ignores the row.
    pub async fn await_response(
        &self,
        session_id: &str,
        reason: AwaitingReason,
    ) -> Result<(), SessionError> {
        let store = self.store();
        let current = store
            .get_session(session_id)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?
            .ok_or_else(|| SessionError::SessionNotFound {
                session_id: session_id.to_string(),
            })?;
        let target = SessionState::Awaiting(reason);
        SessionStateMachine::check_transition(&current.state, &target)?;
        store
            .update_session_state(session_id, &target)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        Ok(())
    }

    /// Transition back to [`SessionState::Active`] after the
    /// awaited response arrives.
    pub async fn resume(&self, session_id: &str) -> Result<(), SessionError> {
        let store = self.store();
        let current = store
            .get_session(session_id)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?
            .ok_or_else(|| SessionError::SessionNotFound {
                session_id: session_id.to_string(),
            })?;
        SessionStateMachine::check_transition(&current.state, &SessionState::Active)?;
        store
            .update_session_state(session_id, &SessionState::Active)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        Ok(())
    }

    /// Terminate a session.  Tears down the sandbox and transitions
    /// the row to [`SessionState::Expired`] (for TTL-driven
    /// terminations) or [`SessionState::Terminated`] (for everything
    /// else).
    ///
    /// `existing` is an optional shortcut: pass the already-loaded
    /// session row to skip an extra round-trip (the reaper does
    /// this).  Pass `None` to load the row from the store.
    pub async fn terminate(
        &self,
        session_id: &str,
        reason: TerminationReason,
        existing: Option<&DelegatedAgentSession>,
    ) -> Result<(), SessionError> {
        let store = self.store();
        let loaded;
        let session = if let Some(s) = existing {
            s
        } else {
            loaded = store
                .get_session(session_id)
                .await
                .map_err(|e| SessionError::Store(e.to_string()))?
                .ok_or_else(|| SessionError::SessionNotFound {
                    session_id: session_id.to_string(),
                })?;
            &loaded
        };

        // If the session is already terminal, there's nothing to
        // do; treat as a no-op for idempotency.
        if session.state.is_terminal() {
            return Ok(());
        }

        // Tear down the sandbox.  We tolerate teardown errors so a
        // failed sandbox does not block the state transition (the
        // operator can still mark the row terminated).
        let sandbox =
            decode_handle(&session.sandbox_handle).map_err(|e| SessionError::Sandbox(e.message))?;
        if let Err(err) = self.sandbox_provisioner.teardown(&sandbox).await {
            tracing::warn!(
                session_id = %session.id,
                error = %err.message,
                "sandbox teardown failed during terminate; continuing with state transition",
            );
        }

        let target = match reason {
            TerminationReason::TtlExpired => SessionState::Expired,
            _ => SessionState::Terminated,
        };
        SessionStateMachine::check_transition(&session.state, &target)?;
        store
            .update_session_state(&session.id, &target)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;

        tracing::info!(
            session_id = %session.id,
            delegated_agent_id = %session.delegated_agent_id,
            scope_key = %session.scope_key,
            reason = reason.as_tag(),
            "delegated agent session terminated",
        );

        Ok(())
    }

    /// One reaper pass.  Find sessions past `expires_at` in state
    /// `Provisioning` or `Active`, terminate each.  Returns the
    /// number of sessions terminated.
    pub async fn reap_expired(&self) -> Result<u32, SessionError> {
        self.reap_expired_at(Utc::now()).await
    }

    /// Same as [`Self::reap_expired`] but with an injectable clock
    /// for tests.
    pub async fn reap_expired_at(&self, now: DateTime<Utc>) -> Result<u32, SessionError> {
        let store = self.store();
        let expired = store
            .find_expired_sessions(now)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        let mut reaped = 0u32;
        for session in expired {
            // Tolerate per-session errors so one bad row does not
            // wedge the whole pass.
            if let Err(err) =
                self.terminate(&session.id, TerminationReason::TtlExpired, Some(&session)).await
            {
                tracing::warn!(
                    session_id = %session.id,
                    error = %err,
                    "session reaper: failed to terminate expired session",
                );
                continue;
            }
            reaped += 1;
        }
        Ok(reaped)
    }
}
