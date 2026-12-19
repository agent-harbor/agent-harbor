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
use ah_local_db::{DelegatedAgentsStore, NewAuditLogEntry, NewDelegatedAgentSession};
use chrono::{DateTime, Duration, Utc};
use sqlx::AnyPool;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use crate::engagement::{
    EngagementDecision, EngagementGateway, EngagementRejectReason, InboundMetadata,
};
use crate::error::{SessionError, TerminationReason};
use crate::sandbox::{
    SandboxError, SandboxHandle, SandboxProvisioner, decode_handle, encode_handle,
};
use crate::scope_key::ScopeKeyInputs;
use crate::state_machine::SessionStateMachine;
use crate::system_prompt::{AssembledSystemPrompt, ContinuityHint, SystemPromptAssembler};
use crate::tool_gateway::AuditWriter;

/// Audit-log kind recorded when an active session's persisted sandbox
/// handle is refused by [`SandboxProvisioner::adopt`] on reuse (the
/// session is then terminated and a fresh one provisioned).
pub const SANDBOX_ADOPTION_REFUSED_AUDIT_KIND: &str = "session_sandbox_handle_refused";

/// Audit-log kind recorded when a new session was admitted under an
/// execution contract ([`SessionAdmission`]); the payload names the contract
/// and the session label it was admitted for.
pub const EXECUTION_CONTRACT_ADMITTED_AUDIT_KIND: &str = "execution_contract_admitted";

/// The launch admission a new session passes before anything is provisioned
/// (`specs/Execution-Profiles.md` § "Admission", "Caller adapters").
///
/// The host's admission resolves the agent's execution settings (workspace,
/// sandbox profile, workspace template, tool scope, sandbox relaxations) to
/// an execution contract, authorizes it and persists it; the session is then
/// provisioned from what the contract admitted. The agent's template, owner,
/// monthly cost budget and session concurrency stay with the agent: the
/// concurrency cap is checked before admission, by the manager.
#[async_trait::async_trait]
pub trait SessionAdmission: Send + Sync {
    /// Admit a new session of `agent` on `scope_key`, labelled
    /// `session_label` (the session's workspace directory name).
    async fn admit(
        &self,
        agent: &DelegatedAgent,
        scope_key: &str,
        session_label: &str,
    ) -> Result<AdmittedSession, String>;
}

/// What [`SessionAdmission::admit`] admitted.
#[derive(Debug, Clone)]
pub struct AdmittedSession {
    /// The persisted contract's identity.
    pub contract_id: String,
    /// The agent with the contract's execution settings applied: what the
    /// session is provisioned from.
    pub agent: DelegatedAgent,
}

/// Per-host orchestrator for delegated-agent sessions.  Clone-cheap
/// (every field is wrapped in `Arc`).
#[derive(Clone)]
pub struct SessionManager {
    pool: Arc<AnyPool>,
    materializer: Arc<Materializer>,
    sandbox_provisioner: Arc<dyn SandboxProvisioner>,
    workspace_root: PathBuf,
    executor_id: String,
    admission: Option<Arc<dyn SessionAdmission>>,
}

/// Inputs to [`SessionManager::get_or_create_session`].
#[derive(Debug, Clone)]
pub struct SessionLookupKey<'a> {
    /// The delegated-agent's id.
    pub delegated_agent_id: &'a str,
    /// The agent's owning tenant.  Required so the workspace-template
    /// lookup is tenant-scoped.
    pub org_id: &'a str,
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
    /// F.14 continuity-across-expiry: when this fresh session was
    /// created on a `scope_key` that already had at least one prior
    /// session row (typically an Expired one), the number of prior
    /// sessions is reported here.  `0` indicates this is the first
    /// session ever on this scope_key.  Consumed by
    /// [`SessionManager::bootstrap_runtime`] to attach a
    /// [`ContinuityHint`](crate::system_prompt::ContinuityHint) to the
    /// system prompt assembler.
    pub prior_sessions_on_scope: u32,
}

/// Result of [`SessionManager::handle_inbound`].  The engagement
/// filter (F.7) gates session resolution: on `Accept` the inbound
/// flows to a real session; on `Rejected` no session row is created
/// and an `engagement_reject` audit row has already been recorded.
///
/// `Accepted` is intentionally larger than `Rejected` because most
/// inbounds in production traffic flow down the Accept path; the
/// outcome is consumed immediately by the dispatcher (no long-lived
/// storage), so the size asymmetry has no allocator impact in
/// practice.  We `Box` neither variant: keeping the handle inline
/// matches what `get_or_create_session` already returns and keeps
/// the call-site ergonomics consistent with F.4.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum InboundOutcome {
    /// Engagement filter accepted; the inbound now has a session
    /// (created or reused).
    Accepted(SessionHandle),
    /// Engagement filter rejected; no session row was created.
    /// The reason carries the audit-grade detail the caller can
    /// surface to dashboards or operator alerts.
    Rejected(EngagementRejectReason),
}

impl InboundOutcome {
    /// True for [`InboundOutcome::Accepted`].
    pub fn is_accepted(&self) -> bool {
        matches!(self, InboundOutcome::Accepted(_))
    }

    /// Borrow the underlying handle if accepted.
    pub fn as_accepted(&self) -> Option<&SessionHandle> {
        match self {
            InboundOutcome::Accepted(h) => Some(h),
            InboundOutcome::Rejected(_) => None,
        }
    }
}

/// Result of [`SessionManager::bootstrap_runtime`]: everything the
/// LLM dispatcher needs to start the model call for the supplied
/// session.
#[derive(Debug, Clone)]
pub struct SessionBootstrap {
    /// The owning session's id.
    pub session_id: String,
    /// Absolute path of the materialized workspace (also where
    /// `AGENTS.md` was read from).
    pub workspace_root: PathBuf,
    /// Assembled trusted system prompt plus its audit hash.
    pub system_prompt: AssembledSystemPrompt,
    /// Initial environment (e.g. `AH_DELEGATED_AGENT_ID`,
    /// `AH_SESSION_ID`) for the agent runtime.  Callers append /
    /// override entries before launching the runtime.
    pub env: BTreeMap<String, String>,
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
            admission: None,
        }
    }

    /// Admit every new session through `admission` before anything is
    /// provisioned.
    #[must_use]
    pub fn with_admission(mut self, admission: Arc<dyn SessionAdmission>) -> Self {
        self.admission = Some(admission);
        self
    }

    fn store(&self) -> DelegatedAgentsStore<'_> {
        DelegatedAgentsStore::new(&self.pool)
    }

    /// Find or create a session for the given key.
    ///
    /// 1. Look up the `Active` (or non-terminal) session with that
    ///    scope_key.  If found, re-admit its persisted sandbox handle
    ///    with [`SandboxProvisioner::adopt`] (it may come from an
    ///    earlier process), bump `last_activity_at` and return.  A
    ///    handle that does not decode or that the provisioner refuses
    ///    terminates that session ([`TerminationReason::Failed`], audit
    ///    kind [`SANDBOX_ADOPTION_REFUSED_AUDIT_KIND`]) and a fresh one
    ///    is created below, as is one terminated concurrently.
    /// 2. Check the agent's `session_max_concurrent` cap.  Return
    ///    [`SessionError::AtMaxConcurrent`] if at cap.
    /// 3. Load the agent's workspace template.
    /// 4. Materialize the workspace under `workspace_root`.
    /// 5. Provision the sandbox via [`SandboxProvisioner::provision`].
    /// 6. Insert a session row with `state = Provisioning`, then
    ///    transition it to `Active` (so callers always see a ready
    ///    session).  If the row cannot be inserted, the provisioned
    ///    sandbox is torn down again (best effort).
    pub async fn get_or_create_session(
        &self,
        agent: &DelegatedAgent,
        key: SessionLookupKey<'_>,
    ) -> Result<SessionHandle, SessionError> {
        let store = self.store();

        // 1. Reuse an existing active session if possible.
        if let Some(existing) = store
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
            } else if let Some(reused) = self.reuse_session(agent, &key, existing, now).await? {
                return Ok(reused);
            }
        }

        // 1a. F.14 continuity-across-expiry: we are about to provision a
        // fresh session on this scope_key.  If a prior session row
        // already exists (typically an Expired one), capture it so we
        // can (a) record a `session_recreated_after_expiry` audit row
        // that links the new session to the prior session_id, and (b)
        // prime the system prompt with a ContinuityHint so the agent
        // knows to call delegated_agent_thread_history on bootstrap.
        let prior_latest = store
            .find_latest_session_by_scope_any_state(key.delegated_agent_id, key.scope_key)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        let prior_sessions_on_scope = store
            .count_sessions_for_scope(key.delegated_agent_id, key.scope_key)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;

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

        // We need a stable per-session label *before* the row
        // exists; we use a UUIDv7 separately from the row's id (the
        // store will assign its own id).  The session label is also
        // the on-disk directory name under `workspace_root`.
        let session_label = uuid::Uuid::now_v7().to_string();

        // 2a. Admission: the session's execution contract is resolved,
        // authorized and persisted before anything is provisioned, and the
        // session is provisioned from what it admitted.
        let admitted = match &self.admission {
            Some(admission) => Some(
                admission
                    .admit(agent, key.scope_key, &session_label)
                    .await
                    .map_err(SessionError::Admission)?,
            ),
            None => None,
        };
        let agent = admitted.as_ref().map_or(agent, |admitted| &admitted.agent);

        // 3. Load the workspace template.
        let template = store
            .get_template(&agent.workspace_template_id, key.org_id)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?
            .ok_or_else(|| SessionError::TemplateNotFound {
                template_id: agent.workspace_template_id.clone(),
            })?;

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
        let sandbox_bytes = match encode_handle(&sandbox_handle) {
            Ok(bytes) => bytes,
            Err(err) => {
                self.teardown_best_effort(&sandbox_handle, "its session row was not created")
                    .await;
                return Err(SessionError::Sandbox(err.message));
            }
        };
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
        // Without its row nothing can reach (or ever tear down) the
        // provisioned handle, so a failed insert releases it here.
        let mut row = match store.create_session(&new_session).await {
            Ok(row) => row,
            Err(err) => {
                self.teardown_best_effort(&sandbox_handle, "its session row was not created")
                    .await;
                return Err(SessionError::Store(err.to_string()));
            }
        };

        // Transition to Active so the caller does not have to do a
        // second round-trip.
        SessionStateMachine::check_transition(&row.state, &SessionState::Active)?;
        store
            .update_session_state(&row.id, &SessionState::Active)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        row.state = SessionState::Active;

        // The admitted contract names the session by its label (the row did
        // not exist yet); this audit row links the two.
        if let Some(admitted) = &admitted {
            store
                .record_audit_log(&NewAuditLogEntry {
                    delegated_agent_id: key.delegated_agent_id.to_string(),
                    session_id: Some(row.id.clone()),
                    ts: Utc::now(),
                    kind: EXECUTION_CONTRACT_ADMITTED_AUDIT_KIND.to_string(),
                    payload: serde_json::json!({
                        "contract_id": admitted.contract_id,
                        "session_label": session_label,
                    }),
                    redactions_applied: None,
                })
                .await
                .map_err(|e| SessionError::Store(e.to_string()))?;
        }

        // F.14: record the recreation-after-expiry transition in the
        // audit log when a prior session row exists on this scope_key.
        // The audit payload links the new session to the prior session
        // and tags whether the prior state was Expired (the documented
        // recreate path) so operators paging the log can distinguish
        // "fresh thread" from "thread resumed after TTL".
        if let Some(prior) = prior_latest.as_ref() {
            let prior_state_tag = prior.state.as_db_tag();
            let payload = serde_json::json!({
                "scope_key": key.scope_key,
                "prior_session_id": prior.id,
                "prior_session_state": prior_state_tag,
                "prior_session_count": prior_sessions_on_scope,
            });
            if let Err(err) = store
                .record_audit_log(&NewAuditLogEntry {
                    delegated_agent_id: key.delegated_agent_id.to_string(),
                    session_id: Some(row.id.clone()),
                    ts: Utc::now(),
                    kind: "session_recreated_after_expiry".to_string(),
                    payload,
                    redactions_applied: None,
                })
                .await
            {
                tracing::warn!(
                    target: "ah_delegated_agent_session::manager",
                    error = %err,
                    delegated_agent_id = %key.delegated_agent_id,
                    scope_key = %key.scope_key,
                    new_session_id = %row.id,
                    prior_session_id = %prior.id,
                    "failed to record session_recreated_after_expiry audit row",
                );
            }
        }

        Ok(SessionHandle {
            session: row,
            workspace: Some(workspace),
            sandbox: sandbox_handle,
            created: true,
            prior_sessions_on_scope,
        })
    }

    /// Hand out the unexpired active session row `existing` again, or
    /// retire it when its sandbox cannot be re-admitted.
    ///
    /// The row's sandbox handle may come from an earlier process (the
    /// provisioner keeps its handles in memory), so it is re-admitted
    /// with [`SandboxProvisioner::adopt`] against the agent's current
    /// sandbox profile and this manager's workspace root before it is
    /// returned.  When the handle cannot be decoded or the provisioner
    /// refuses it (a workspace that is gone, a profile the agent no
    /// longer uses, a row that was tampered with), the session is
    /// terminated with [`TerminationReason::Failed`], the refusal is
    /// recorded in the audit log, and `None` tells the caller to
    /// provision a fresh session the ordinary way.  A refused handle is
    /// never handed out, and nothing is granted beyond what a fresh
    /// provision would grant.
    ///
    /// The session row, not the provisioner, decides whether a session
    /// may still run: a provisioner does not remember the handles it
    /// tore down (that memory would grow with every session and is lost
    /// on restart anyway).  [`Self::terminate`] therefore marks the row
    /// terminal before it tears the sandbox down, and the row is read
    /// again after a successful adoption: if a concurrent termination
    /// committed in between, the just-adopted handle is torn down again
    /// and `None` is returned, so a terminated session is never
    /// resurrected.
    async fn reuse_session(
        &self,
        agent: &DelegatedAgent,
        key: &SessionLookupKey<'_>,
        mut existing: DelegatedAgentSession,
        now: DateTime<Utc>,
    ) -> Result<Option<SessionHandle>, SessionError> {
        let store = self.store();
        let adoption = match decode_handle(&existing.sandbox_handle) {
            Ok(sandbox) => match self
                .sandbox_provisioner
                .adopt(&sandbox, &agent.sandbox_profile_id, &self.workspace_root)
                .await
            {
                Ok(()) => Ok(sandbox),
                Err(err) => Err((Some(sandbox), err)),
            },
            Err(err) => Err((None, err)),
        };
        let sandbox = match adoption {
            Ok(sandbox) => sandbox,
            Err((sandbox, err)) => {
                self.retire_refused_session(key, &existing, sandbox.as_ref(), &err).await?;
                return Ok(None);
            }
        };

        let still_live = store
            .get_session(&existing.id)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?
            .is_some_and(|row| !row.state.is_terminal());
        if !still_live {
            // Terminated concurrently: the terminating call may have torn
            // the sandbox down before this adoption re-admitted it.
            self.teardown_best_effort(&sandbox, "session terminated while it was being reused")
                .await;
            return Ok(None);
        }

        let new_expires = now + Duration::seconds(agent.session_ttl_secs as i64);
        store
            .touch_session(&existing.id, now, new_expires)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        existing.last_activity_at = now;
        existing.expires_at = new_expires;
        existing.message_count = existing.message_count.saturating_add(1);
        Ok(Some(SessionHandle {
            session: existing,
            workspace: None,
            sandbox,
            created: false,
            prior_sessions_on_scope: 0,
        }))
    }

    /// Terminate `existing`, whose persisted sandbox handle could not
    /// be decoded (`sandbox` is `None`) or was refused by
    /// [`SandboxProvisioner::adopt`], and record the refusal in the
    /// audit log as [`SANDBOX_ADOPTION_REFUSED_AUDIT_KIND`] (best
    /// effort, like the other audit rows the manager writes).
    async fn retire_refused_session(
        &self,
        key: &SessionLookupKey<'_>,
        existing: &DelegatedAgentSession,
        sandbox: Option<&SandboxHandle>,
        err: &SandboxError,
    ) -> Result<(), SessionError> {
        tracing::warn!(
            target: "ah_delegated_agent_session::manager",
            session_id = %existing.id,
            delegated_agent_id = %key.delegated_agent_id,
            error = %err.message,
            "persisted sandbox handle refused; terminating the session and provisioning a \
             fresh one",
        );
        let payload = serde_json::json!({
            "scope_key": key.scope_key,
            "sandbox_handle_id": sandbox.map(|s| s.id.as_str()),
            "sandbox_kind": sandbox.map(|s| s.kind.as_str()),
            "error": err.message,
        });
        if let Err(audit_err) = self
            .store()
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: key.delegated_agent_id.to_string(),
                session_id: Some(existing.id.clone()),
                ts: Utc::now(),
                kind: SANDBOX_ADOPTION_REFUSED_AUDIT_KIND.to_string(),
                payload,
                redactions_applied: None,
            })
            .await
        {
            tracing::warn!(
                target: "ah_delegated_agent_session::manager",
                error = %audit_err,
                session_id = %existing.id,
                "failed to record {SANDBOX_ADOPTION_REFUSED_AUDIT_KIND} audit row",
            );
        }
        self.terminate(
            &existing.id,
            TerminationReason::Failed(format!("sandbox handle refused: {}", err.message)),
            Some(existing),
        )
        .await
    }

    /// Tear `sandbox` down, logging (not returning) a failure: used
    /// where the caller is already abandoning the handle and a failed
    /// teardown must not mask the original outcome.
    async fn teardown_best_effort(&self, sandbox: &SandboxHandle, why: &str) {
        if let Err(err) = self.sandbox_provisioner.teardown(sandbox).await {
            tracing::warn!(
                target: "ah_delegated_agent_session::manager",
                sandbox_handle_id = %sandbox.id,
                error = %err.message,
                "sandbox teardown failed ({why}); the handle stays live until process exit",
            );
        }
    }

    /// Pre-session gate: evaluate the engagement filter (F.7), then
    /// on `Accept` resolve or create the session via
    /// [`Self::get_or_create_session`].
    ///
    /// On `Reject`, the engagement gateway writes an
    /// `engagement_reject` audit row (no session row is created) and
    /// this method returns [`InboundOutcome::Rejected`] carrying the
    /// reason for the caller's dashboards / metrics.
    ///
    /// This is the canonical inbound entrypoint.  Downstream callers
    /// (the AMPA inbound dispatcher) should ALWAYS go through this
    /// method, NOT through `get_or_create_session` directly, so the
    /// engagement filter cannot be bypassed.
    ///
    /// `audit_writer` is the same trait F.6 introduced for the Tool
    /// Gateway; reuse a single writer per host so all delegated-agent
    /// audit rows flow through one chokepoint.
    pub async fn handle_inbound(
        &self,
        agent: &DelegatedAgent,
        key: SessionLookupKey<'_>,
        inbound: &InboundMetadata<'_>,
        audit_writer: Arc<dyn AuditWriter>,
    ) -> Result<InboundOutcome, SessionError> {
        let gateway = EngagementGateway::new(agent.engagement_filter.clone(), audit_writer);
        match gateway.evaluate(&agent.id, inbound).await {
            EngagementDecision::Reject(reason) => Ok(InboundOutcome::Rejected(reason)),
            EngagementDecision::Accept => {
                let handle = self.get_or_create_session(agent, key).await?;
                Ok(InboundOutcome::Accepted(handle))
            }
        }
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

    /// Terminate a session.  Transitions the row to
    /// [`SessionState::Expired`] (for TTL-driven terminations) or
    /// [`SessionState::Terminated`] (for everything else), then tears
    /// down the sandbox (best effort: a teardown failure is logged).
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

        // Mark the row terminal first: the row, not the provisioner,
        // records that the session is over (a provisioner forgets the
        // handles it tore down), so a reuse racing this call either
        // sees the terminal row or re-reads it after adopting the
        // handle and lets it go (see `reuse_session`).  A failed state
        // update returns before anything is torn down, leaving the
        // session consistent and usable.
        let target = match reason {
            TerminationReason::TtlExpired => SessionState::Expired,
            _ => SessionState::Terminated,
        };
        SessionStateMachine::check_transition(&session.state, &target)?;
        store
            .update_session_state(&session.id, &target)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;

        // Tear down the sandbox.  We tolerate teardown errors (and a
        // handle that does not decode) so a failed sandbox does not
        // block termination: the row is already terminal, so the
        // handle is never handed out again.
        match decode_handle(&session.sandbox_handle) {
            Ok(sandbox) => {
                if let Err(err) = self.sandbox_provisioner.teardown(&sandbox).await {
                    tracing::warn!(
                        session_id = %session.id,
                        error = %err.message,
                        "sandbox teardown failed during terminate; the session is terminated",
                    );
                }
            }
            Err(err) => tracing::warn!(
                session_id = %session.id,
                error = %err.message,
                "sandbox handle does not decode; terminated the session without a teardown",
            ),
        }

        tracing::info!(
            session_id = %session.id,
            delegated_agent_id = %session.delegated_agent_id,
            scope_key = %session.scope_key,
            reason = reason.as_tag(),
            "delegated agent session terminated",
        );

        Ok(())
    }

    /// Bootstrap the LLM runtime for a session (Phase F.5).
    ///
    /// Reads `AGENTS.md` from the session's materialized workspace,
    /// wraps it in the host-controlled trusted-prompt envelope, writes
    /// an `agent_runtime_bootstrap` row to `delegated_agent_audit_log`
    /// (carrying the assembled prompt's `system_hash`), and returns a
    /// [`SessionBootstrap`] handle the agent runtime / LLM dispatcher
    /// uses to start the model call.
    ///
    /// The returned environment is the minimum identity scaffold the
    /// runtime needs to know which agent / tenant / session it is
    /// operating as.  Secrets / config from the materialized workspace
    /// flow through [`MaterializedWorkspace::env`] instead.
    pub async fn bootstrap_runtime(
        &self,
        session: &DelegatedAgentSession,
    ) -> Result<SessionBootstrap, SessionError> {
        let workspace_root = PathBuf::from(&session.workspace_path);

        // F.14 continuity-across-expiry hint: when prior session rows
        // exist on this scope_key (other than the current session), the
        // assembler renders a paragraph priming the agent to call
        // delegated_agent_thread_history.  We compute the count by
        // subtracting 1 (the current session) from the total -- this
        // way, when the current session is the only row on the
        // scope_key, the hint count is 0 and no paragraph is rendered.
        let store = self.store();
        let total = store
            .count_sessions_for_scope(&session.delegated_agent_id, &session.scope_key)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        let prior_count = total.saturating_sub(1) as usize;
        let hint = (prior_count > 0).then(|| ContinuityHint {
            prior_scope_key: session.scope_key.clone(),
            prior_session_id_count: prior_count,
        });

        let assembler =
            SystemPromptAssembler::new(workspace_root.clone()).with_continuity_hint(hint);
        let system_prompt = assembler
            .assemble()
            .await
            .map_err(|e| SessionError::SystemPrompt(e.to_string()))?;

        // Record the bootstrap in the audit log so operators can
        // verify which prompt hash was used for this session.
        let store = self.store();
        let payload = serde_json::json!({
            "system_hash": system_prompt.system_hash,
            "agents_md_present": system_prompt.agents_md.is_some(),
        });
        store
            .record_audit_log(&NewAuditLogEntry {
                delegated_agent_id: session.delegated_agent_id.clone(),
                session_id: Some(session.id.clone()),
                ts: Utc::now(),
                kind: "agent_runtime_bootstrap".to_string(),
                payload,
                redactions_applied: None,
            })
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;

        // Identity scaffold for the runtime.  Kept narrow on purpose:
        // anything else (per-template env vars, secrets) lives on the
        // materialized workspace.
        let mut env = BTreeMap::new();
        env.insert(
            "AH_DELEGATED_AGENT_ID".to_string(),
            session.delegated_agent_id.clone(),
        );
        env.insert("AH_SESSION_ID".to_string(), session.id.clone());
        // The session row does not carry org_id directly; the
        // agent's tenant is the source of truth and the caller knows
        // it from the parent agent lookup.  We still surface a slot
        // here so the runtime always sees the variable defined; the
        // caller can replace it via [`SessionBootstrap::env`] before
        // launching the runtime.  The session row carries
        // `executor_id`; expose it too.
        env.insert("AH_EXECUTOR_ID".to_string(), session.executor_id.clone());

        Ok(SessionBootstrap {
            session_id: session.id.clone(),
            workspace_root,
            system_prompt,
            env,
        })
    }

    /// Same as [`Self::bootstrap_runtime`] but also stamps the
    /// agent's tenant id into the environment scaffold.  Most callers
    /// have the parent [`DelegatedAgent`] handy already; this saves
    /// them from cloning + mutating the env map themselves.
    pub async fn bootstrap_runtime_with_agent(
        &self,
        session: &DelegatedAgentSession,
        agent: &DelegatedAgent,
    ) -> Result<SessionBootstrap, SessionError> {
        let mut boot = self.bootstrap_runtime(session).await?;
        boot.env.insert("AH_TENANT_ID".to_string(), agent.org_id.clone());
        Ok(boot)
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
        let ids = self.reap_idle_sessions_at(now).await?;
        // Clamp to u32 the way the legacy callers expect; the F.14
        // entry point ([`Self::reap_idle_sessions_at`]) is preferred
        // for new code because it surfaces the per-session ids.
        Ok(u32::try_from(ids.len()).unwrap_or(u32::MAX))
    }

    /// F.14 idle-reaper entry point.  Same passes as
    /// [`Self::reap_expired_at`] but returns the ids of the
    /// newly-expired sessions (in the order they were reaped) so
    /// callers can audit-log the transition or fan out per-session
    /// follow-on work.
    ///
    /// Idempotent: once a session is transitioned to Expired, the
    /// store's `find_expired_sessions` excludes it (state filter is
    /// `IN ('provisioning', 'active')`), so a second call on the same
    /// set returns an empty Vec.
    pub async fn reap_idle_sessions_at(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<String>, SessionError> {
        let store = self.store();
        let expired = store
            .find_expired_sessions(now)
            .await
            .map_err(|e| SessionError::Store(e.to_string()))?;
        let mut reaped_ids = Vec::with_capacity(expired.len());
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
            reaped_ids.push(session.id);
        }
        Ok(reaped_ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted_handle() -> SessionHandle {
        let now = Utc::now();
        SessionHandle {
            session: DelegatedAgentSession {
                id: "session-1".into(),
                delegated_agent_id: "agent-1".into(),
                scope_key: "thread:mastodon:install-1:th-1".into(),
                sandbox_handle: Vec::new(),
                workspace_path: "/srv/sessions/session-1".into(),
                executor_id: "executor-1".into(),
                started_at: now,
                last_activity_at: now,
                expires_at: now + Duration::seconds(60),
                message_count: 1,
                state: SessionState::Active,
            },
            workspace: None,
            sandbox: SandboxHandle {
                id: "sandbox-1".into(),
                workspace_path: PathBuf::from("/srv/sessions/session-1"),
                kind: "stub".into(),
            },
            created: true,
            prior_sessions_on_scope: 0,
        }
    }

    /// `InboundOutcome::is_accepted` / `as_accepted` report the engagement
    /// decision: an accepted inbound exposes its session handle, a
    /// rejected one is not accepted and has none.
    #[test]
    fn inbound_outcome_reports_the_engagement_decision() {
        let accepted = InboundOutcome::Accepted(accepted_handle());
        assert!(accepted.is_accepted());
        assert_eq!(
            accepted.as_accepted().map(|handle| handle.session.id.as_str()),
            Some("session-1")
        );

        let rejected = InboundOutcome::Rejected(EngagementRejectReason::BlockedAuthor {
            author_id: "@spammer".into(),
        });
        assert!(!rejected.is_accepted());
        assert!(rejected.as_accepted().is_none());
    }
}
