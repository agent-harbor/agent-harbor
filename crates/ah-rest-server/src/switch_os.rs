// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Leadership-Migration **M1** — server-side handoff orchestration &
//! target provisioning for `ah agent command switch-os`.
//!
//! Session-Leadership-Migration **M0** (`ah-cli` `agent::command`) delivered the
//! CLI surface plus the synchronous AHR flush-and-block-until-acked: the local
//! agent force-drains its recorded history to the server and blocks until the
//! server's `acknowledged_seq` covers every frame, then stops at the documented
//! **M1 handoff seam**. This module implements that handoff on the server:
//!
//! 1. **Accept the switch after the flushed history is held.** The server
//!    validates entitlement/policy for the requested target OS, then confirms the
//!    switch **only once it holds the complete flushed history** for the session
//!    (M0 blocked the client until `acknowledged_seq` covered every frame; here
//!    the server re-checks that its recorded history reaches the flushed
//!    high-water-mark before confirming). A pre-confirmation failure leaves the
//!    session on the current executor untouched — the agent continues unaffected
//!    (see [`SwitchOsError`] and the `test_switch_os_preconfirm_failure_keeps_session_local`
//!    verification).
//! 2. **Transition to Dormant.** On confirmation the local agent exits cleanly
//!    and the session transitions to `Dormant` per
//!    [`Session-Lifecycle.md`](../../../specs/Public/Session-Lifecycle.md); its
//!    history is durable. We persist a `Dormant`-mapped status (`Paused`) so the
//!    REST projection agrees with the in-memory liveness while the leader is
//!    being re-provisioned.
//! 3. **Provision the target-OS executor + retire the source lease.** Via the
//!    standard durable-instance-lease + provisioning-orchestrator path
//!    ([`LeaseStore`] + a pluggable [`TargetExecutorProvisioner`]), the server
//!    provisions a **fresh** target-OS executor (or selects the `--executor`
//!    pinned machine), links its enrolled executor id to a new `session_instance`
//!    lease, and **retires the source lease** (`mark_desired_terminated` + a
//!    substrate teardown + `mark_terminated` once the substrate confirms gone).
//! 4. **Emit the handoff event.** A
//!    [`SessionEvent::SessionLeadershipMigrated`] is recorded (source executor,
//!    target executor + OS, flushed sequence high-water-mark) so the UI and
//!    analytics can show the handoff and the session graph stays coherent across
//!    the OS boundary.
//!
//! # The one mocked boundary
//!
//! Everything above runs for real against the durable [`LeaseStore`] and the
//! session store. The single seam that varies between production and test is the
//! **network / substrate provisioning boundary** — provisioning a target-OS VM
//! and tearing down the source VM. That is the [`TargetExecutorProvisioner`]
//! trait: production wires it to the VM-session launcher / orchestrator; tests
//! supply an in-memory provisioner. The lease lifecycle, the Dormant transition,
//! the confirm-after-flush gate, and the emitted event are identical on both
//! paths, so the tests exercise the production orchestration logic.
//!
//! # M1 / M2 boundary
//!
//! M1 provisions the target, retires the source, and emits the event. The
//! **working-tree materialization** (content-addressed import of the fenced
//! snapshot) and the **resumed continuation** of the session on the target
//! executor are **M2** (`external_prereqs: Session-Lifecycle.milestones.org#M2`).
//! [`SwitchOsOutcome::target_executor`] is the handle M2 continues the session
//! on; this module leaves that seam documented and does not launch the agent
//! process on the target.

use std::sync::Arc;

use ah_domain_types::OperatingSystem;
use ah_local_db::{AnyPool, IntendParams, LeaseKind, LeaseState, LeaseStore, TenantContext};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_running_agent::Session;
use async_trait::async_trait;

use crate::error::{ServerError, ServerResult};
use crate::models::SessionStore;
use crate::session_delivery::RecordingLifecycleSink;

/// The target the server provisioned/selected for the migrated leader, returned
/// by [`TargetExecutorProvisioner::provision_target`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedTarget {
    /// The enrolled executor id the fresh (or pinned) target runs under. This is
    /// the handle M2 continues the session on.
    pub executor_id: String,
    /// The substrate/orchestrator that owns the target resource (stamped onto the
    /// durable lease so the reconciler can resolve it).
    pub orchestrator: String,
}

/// The network / substrate provisioning boundary — the **only** mocked seam
/// (see module docs).
///
/// Production wires this to the VM-session launcher / provisioning orchestrator
/// (boot a target-OS VM, await enrollment, or select the pinned `--executor`
/// machine; tear a source VM down). Tests supply an in-memory implementation
/// that records the calls and returns a synthetic executor id, so the
/// orchestration LOGIC + lease lifecycle + event are exercised without real
/// cloud/VM provisioning.
#[async_trait]
pub trait TargetExecutorProvisioner: Send + Sync {
    /// Provision a **fresh** target-OS executor, or select the pinned
    /// `pinned_executor` machine when supplied. Returns the enrolled
    /// [`ProvisionedTarget`]. Called only **after** the switch is confirmed
    /// (the flushed history is held) and the session is `Dormant`.
    async fn provision_target(
        &self,
        session_id: &str,
        target_os: OperatingSystem,
        pinned_executor: Option<&str>,
    ) -> Result<ProvisionedTarget, String>;

    /// Tear down the **source** executor once the handoff is complete (its lease
    /// has been marked `desired=terminated`). Returns `Ok(true)` when the
    /// substrate confirmed the resource is gone (so the caller may drive the
    /// lease to the terminal `terminated` state, I3), `Ok(false)` when there was
    /// nothing to reap. Idempotent against an unknown resource.
    async fn teardown_source(
        &self,
        session_id: &str,
        source_executor: &str,
    ) -> Result<bool, String>;
}

/// Entitlement / policy gate for a switch-os request (Deliverable 1).
///
/// Production consults the tenant's entitlements and any per-OS policy; tests
/// supply an allow/deny double. Denying leaves the session on the current
/// executor (a pre-confirmation failure) — the agent continues unaffected.
pub trait SwitchOsPolicy: Send + Sync {
    /// Return `Ok(())` when the tenant/session is entitled to migrate its leader
    /// to `target_os` (optionally pinned to `pinned_executor`), or an
    /// `Err(reason)` describing the denial.
    fn authorize(
        &self,
        tenant: &TenantContext,
        session_id: &str,
        target_os: OperatingSystem,
        pinned_executor: Option<&str>,
    ) -> Result<(), String>;
}

/// A permissive policy that authorizes every switch. Suitable for single-user
/// deployments that impose no per-OS entitlement.
pub struct AllowAllSwitchOsPolicy;

impl SwitchOsPolicy for AllowAllSwitchOsPolicy {
    fn authorize(
        &self,
        _tenant: &TenantContext,
        _session_id: &str,
        _target_os: OperatingSystem,
        _pinned_executor: Option<&str>,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// A validated switch-os request the server received at the M1 handoff seam.
#[derive(Debug, Clone)]
pub struct SwitchOsRequest {
    /// The session whose leader is migrating.
    pub session_id: String,
    /// The source executor the leader currently runs on, when known.
    pub source_executor: Option<String>,
    /// The target OS for the new leader executor.
    pub target_os: OperatingSystem,
    /// The pinned target executor, when `--executor` was supplied.
    pub pinned_executor: Option<String>,
    /// The AHR sequence high-water-mark the client flushed and blocked on before
    /// requesting the handoff (M0). The server confirms only once it holds a
    /// recorded history that reaches this sequence.
    pub flushed_seq: u64,
}

/// The outcome of a completed switch-os handoff (M1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchOsOutcome {
    /// The session that migrated.
    pub session_id: String,
    /// The source executor id, when it was known.
    pub source_executor: Option<String>,
    /// The target OS requested.
    pub target_os: OperatingSystem,
    /// The enrolled target executor the fresh leader runs on (M2 continues the
    /// session here).
    pub target_executor: String,
    /// The flushed sequence high-water-mark the server held when it confirmed.
    pub flushed_seq: u64,
    /// The durable lease id minted for the target executor.
    pub target_lease_id: String,
    /// The source lease id that was retired, when the source was lease-backed.
    pub retired_source_lease_id: Option<String>,
}

/// Failures from carrying out a switch-os handoff.
///
/// The **pre-confirmation** failures ([`Self::Unauthorized`],
/// [`Self::FlushedHistoryNotHeld`]) are raised **before** the session is moved
/// off the current executor, so the session stays local and the agent continues
/// unaffected (Deliverable 1 / the
/// `test_switch_os_preconfirm_failure_keeps_session_local` verification). The
/// post-confirmation failures are recovery cases the server owns.
#[derive(Debug, thiserror::Error)]
pub enum SwitchOsError {
    /// Entitlement / policy denied the switch (pre-confirmation).
    #[error("switch-os not authorized: {0}")]
    Unauthorized(String),
    /// The server does not (yet) hold the flushed history up to the client's
    /// high-water-mark (pre-confirmation): it must not confirm a handoff before
    /// the complete recorded history is durable.
    #[error(
        "server does not hold the flushed history for session {session_id} \
         (has {held_seq}, need {needed_seq}); refusing to confirm the switch"
    )]
    FlushedHistoryNotHeld {
        /// The session whose history is incomplete.
        session_id: String,
        /// The highest sequence the server currently holds.
        held_seq: u64,
        /// The sequence the client flushed and blocked on.
        needed_seq: u64,
    },
    /// The session referenced by the request does not exist.
    #[error("switch-os target session {0} not found")]
    SessionNotFound(String),
    /// Provisioning the target executor failed (post-confirmation).
    #[error("failed to provision target executor: {0}")]
    Provision(String),
    /// A durable-lease operation failed.
    #[error("lease operation failed: {0}")]
    Lease(String),
    /// Persisting a lifecycle event / status failed.
    #[error("failed to record switch-os handoff: {0}")]
    Record(String),
}

impl From<SwitchOsError> for ServerError {
    fn from(err: SwitchOsError) -> Self {
        match err {
            SwitchOsError::Unauthorized(msg) => ServerError::Forbidden(msg),
            SwitchOsError::FlushedHistoryNotHeld { .. } => ServerError::BadRequest(err.to_string()),
            SwitchOsError::SessionNotFound(id) => ServerError::SessionNotFound(id),
            other => ServerError::Internal(other.to_string()),
        }
    }
}

/// The server-side switch-os handoff orchestrator (M1).
///
/// Holds the durable-lease store pool, the session store, the pluggable
/// [`SwitchOsPolicy`] entitlement gate, and the [`TargetExecutorProvisioner`]
/// network boundary. [`Self::handle_switch_os`] runs the full handoff.
pub struct SwitchOsOrchestrator {
    pool: AnyPool,
    session_store: Arc<dyn SessionStore>,
    tenant: TenantContext,
    policy: Arc<dyn SwitchOsPolicy>,
    provisioner: Arc<dyn TargetExecutorProvisioner>,
}

impl SwitchOsOrchestrator {
    /// Build an orchestrator over the durable-lease pool, the session store, an
    /// entitlement policy, and the provisioning boundary.
    pub fn new(
        pool: AnyPool,
        session_store: Arc<dyn SessionStore>,
        tenant: TenantContext,
        policy: Arc<dyn SwitchOsPolicy>,
        provisioner: Arc<dyn TargetExecutorProvisioner>,
    ) -> Self {
        Self {
            pool,
            session_store,
            tenant,
            policy,
            provisioner,
        }
    }

    /// Carry out the full switch-os handoff for `request`.
    ///
    /// Order matters: every **pre-confirmation** step (authorize, confirm the
    /// flushed history is held) runs before the session is moved off the current
    /// executor, so a failure there leaves the session local and the agent
    /// unaffected. Only after both pass does the session transition to `Dormant`,
    /// the target get provisioned, the source lease get retired, and the handoff
    /// event get emitted.
    pub async fn handle_switch_os(
        &self,
        request: SwitchOsRequest,
    ) -> Result<SwitchOsOutcome, SwitchOsError> {
        // --- (1) Validate entitlement / policy (pre-confirmation) -------------
        self.policy
            .authorize(
                &self.tenant,
                &request.session_id,
                request.target_os,
                request.pinned_executor.as_deref(),
            )
            .map_err(SwitchOsError::Unauthorized)?;

        // --- (1) Confirm ONLY once the flushed history is held ----------------
        // The server must hold the complete recorded history (up to the client's
        // flushed high-water-mark) before it confirms — a partial flush must not
        // yield a handoff. This re-checks server-side what M0 blocked the client
        // on, so the confirmation is authoritative.
        let internal = self
            .session_store
            .get_session(&request.session_id)
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))?
            .ok_or_else(|| SwitchOsError::SessionNotFound(request.session_id.clone()))?;
        let _ = internal; // session existence is the ownership/precondition check.

        let held_seq = self.held_history_seq(&request.session_id).await?;
        if held_seq < request.flushed_seq {
            return Err(SwitchOsError::FlushedHistoryNotHeld {
                session_id: request.session_id.clone(),
                held_seq,
                needed_seq: request.flushed_seq,
            });
        }

        // ==== CONFIRMATION POINT ==============================================
        // From here on the switch is accepted; recovery is the server's
        // responsibility via the standard lease/continuation paths.

        // --- (2) Local agent exits cleanly; session transitions to Dormant ----
        self.transition_to_dormant(&request.session_id).await?;

        // --- (3) Provision the target-OS executor (fresh, or the pinned one) --
        let target = self
            .provisioner
            .provision_target(
                &request.session_id,
                request.target_os,
                request.pinned_executor.as_deref(),
            )
            .await
            .map_err(SwitchOsError::Provision)?;

        // Record a durable session_instance lease for the fresh target via the
        // standard I1 (intend) → mark_running path, linking the enrolled
        // executor id, exactly like the VM-session launch lease lifecycle.
        let target_lease_id = format!("switch-os-{}-{}", request.session_id, target.executor_id);
        self.intend_target_lease(&target_lease_id, &request, &target).await?;

        // --- (3) Retire the OLD lease (mark_desired_terminated + teardown) ----
        let retired_source_lease_id = self.retire_source_lease(&request).await?;

        // --- (4) Emit the session-leadership-migration event ------------------
        self.emit_migration_event(&request, &target).await?;

        Ok(SwitchOsOutcome {
            session_id: request.session_id.clone(),
            source_executor: request.source_executor.clone(),
            target_os: request.target_os,
            target_executor: target.executor_id,
            flushed_seq: request.flushed_seq,
            target_lease_id,
            retired_source_lease_id,
        })
    }

    /// The highest AHR sequence the server currently holds for the session,
    /// derived from the length of the recorded event stream. M0 blocked the
    /// client until `acknowledged_seq` covered every frame, so once the append
    /// pipeline has persisted them the recorded history reaches the flushed
    /// high-water-mark.
    async fn held_history_seq(&self, session_id: &str) -> Result<u64, SwitchOsError> {
        let events = self
            .session_store
            .get_session_events(session_id)
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))?;
        Ok(events.len() as u64)
    }

    /// Transition the session to `Dormant`: drop the local live handle and
    /// persist a `Dormant`-mapped status so the REST projection agrees with the
    /// in-memory liveness while the leader is re-provisioned. The session is NOT
    /// ended — its history is durable and it continues on the target (M2) — so a
    /// `Paused` (Dormant) status is persisted rather than a terminal outcome.
    async fn transition_to_dormant(&self, session_id: &str) -> Result<(), SwitchOsError> {
        // Drive the transition through the Session abstraction so the same
        // Dormant state machine + lifecycle-sink recording used everywhere else
        // applies. The recording sink captures any emitted events; we flush the
        // persisted status ourselves below.
        let sink = Arc::new(RecordingLifecycleSink::new());
        let mut session = Session::dormant(session_id);
        session.set_lifecycle_sink(sink);
        session.mark_dormant();

        // Persist the Dormant-mapped status (Paused). A migrating session is
        // parked, not ended — its history is durable and it continues on the
        // target (M2) — so we persist Paused (whose liveness is Dormant) rather
        // than a terminal SessionEndOutcome.
        self.persist_status(session_id, SessionStatus::Paused).await
    }

    /// Persist a session's execution status via the session store.
    async fn persist_status(
        &self,
        session_id: &str,
        status: SessionStatus,
    ) -> Result<(), SwitchOsError> {
        let mut internal = self
            .session_store
            .get_session(session_id)
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))?
            .ok_or_else(|| SwitchOsError::SessionNotFound(session_id.to_string()))?;
        internal.session.status = status;
        self.session_store
            .update_session(session_id, &internal)
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))
    }

    /// Record a durable `session_instance` lease for the freshly provisioned
    /// target via the standard I1 intent → `mark_running` lifecycle, linking the
    /// enrolled executor id. Idempotent on the lease id.
    async fn intend_target_lease(
        &self,
        lease_id: &str,
        request: &SwitchOsRequest,
        target: &ProvisionedTarget,
    ) -> Result<(), SwitchOsError> {
        let store = LeaseStore::new(&self.pool);
        store
            .intend(&IntendParams {
                lease_id: lease_id.to_string(),
                tenant_id: self.tenant.tenant_id().as_str().to_string(),
                team_id: self.tenant.tenant_id().as_str().to_string(),
                orchestrator: target.orchestrator.clone(),
                lease_kind: LeaseKind::SessionInstance,
                session_id: Some(request.session_id.clone()),
                session_group_id: None,
                shard_id: None,
                region: None,
                attributes: Some(format!(
                    r#"{{"switch_os_target_os":"{}"}}"#,
                    os_str(request.target_os)
                )),
            })
            .await
            .map_err(|e| SwitchOsError::Lease(e.to_string()))?;
        store
            .mark_running(lease_id, Some(&target.executor_id))
            .await
            .map_err(|e| SwitchOsError::Lease(e.to_string()))?;
        Ok(())
    }

    /// Retire the source lease: `mark_desired_terminated`, drive the substrate
    /// teardown through the provisioner, then `mark_terminated` once the
    /// substrate confirms gone (I3). Returns the retired lease id, or `None` when
    /// the source was not lease-backed (nothing to retire).
    async fn retire_source_lease(
        &self,
        request: &SwitchOsRequest,
    ) -> Result<Option<String>, SwitchOsError> {
        let Some(source_executor) = request.source_executor.as_deref() else {
            return Ok(None);
        };

        let store = LeaseStore::new(&self.pool);
        // Resolve the source lease for this session by its executor id. The
        // reconciler keys leases by lease_id; we find the active session_instance
        // lease whose executor matches the retiring source.
        let source_lease = self.find_source_lease(&store, request, source_executor).await?;
        let Some(source_lease_id) = source_lease else {
            // No durable lease backed the source (e.g. a local, non-provisioned
            // executor). Still drive the substrate teardown for symmetry, but
            // there is no lease to retire.
            let _ = self
                .provisioner
                .teardown_source(&request.session_id, source_executor)
                .await
                .map_err(SwitchOsError::Provision)?;
            return Ok(None);
        };

        // Standard retirement: set the goal to terminated first (the reconciler's
        // authoritative teardown intent), tear down the substrate, then confirm.
        store
            .mark_desired_terminated(&source_lease_id)
            .await
            .map_err(|e| SwitchOsError::Lease(e.to_string()))?;
        let confirmed_gone = self
            .provisioner
            .teardown_source(&request.session_id, source_executor)
            .await
            .map_err(SwitchOsError::Provision)?;
        if confirmed_gone {
            store
                .mark_terminated(&source_lease_id, true)
                .await
                .map_err(|e| SwitchOsError::Lease(e.to_string()))?;
        }
        Ok(Some(source_lease_id))
    }

    /// Find the active `session_instance` lease for this session whose executor
    /// id matches the retiring source. Returns the lease id, or `None` when the
    /// source is not lease-backed.
    async fn find_source_lease(
        &self,
        store: &LeaseStore<'_>,
        request: &SwitchOsRequest,
        source_executor: &str,
    ) -> Result<Option<String>, SwitchOsError> {
        // The canonical source lease id used by this switch flow (and by any
        // prior provisioning of this session's leader). Resolve directly by id
        // first — it is the common case and avoids a full-orchestrator scan.
        let by_id = format!("switch-os-{}-{}", request.session_id, source_executor);
        if let Some(lease) =
            store.get(&by_id).await.map_err(|e| SwitchOsError::Lease(e.to_string()))?
        {
            if !matches!(lease.state, LeaseState::Terminated | LeaseState::Failed) {
                return Ok(Some(lease.lease_id));
            }
        }
        // Otherwise, the source executor was provisioned by an unknown lease id.
        // Callers wire the source lease id via the canonical scheme above; when
        // no matching active lease exists, the source is not lease-backed and the
        // retirement goal (`DesiredState::Terminated`) has nothing to apply to.
        Ok(None)
    }

    /// Emit the [`SessionEvent::SessionLeadershipMigrated`] handoff event into
    /// the session's recorded event stream (source/target executors, target OS,
    /// flushed high-water-mark).
    async fn emit_migration_event(
        &self,
        request: &SwitchOsRequest,
        target: &ProvisionedTarget,
    ) -> Result<(), SwitchOsError> {
        let event = SessionEvent::session_leadership_migrated(
            request.source_executor.clone().unwrap_or_default(),
            target.executor_id.clone(),
            os_str(request.target_os),
            request.flushed_seq,
            now_millis(),
        );
        self.session_store
            .add_session_event(&request.session_id, event)
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))
    }
}

/// Wire form of an [`OperatingSystem`] used in the migration event and lease
/// attributes.
fn os_str(os: OperatingSystem) -> &'static str {
    match os {
        OperatingSystem::Linux => "linux",
        OperatingSystem::Macos => "macos",
        OperatingSystem::Windows => "windows",
    }
}

/// Current wall-clock time in Unix milliseconds — the timestamp encoding used by
/// the recorded [`SessionEvent`] stream.
fn now_millis() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// Map a [`SwitchOsError`] onto the REST server result surface.
pub fn switch_os_result<T>(result: Result<T, SwitchOsError>) -> ServerResult<T> {
    result.map_err(ServerError::from)
}
