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
//!    [`Session-Lifecycle.md`](../../../specs/Session-Lifecycle.md); its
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
//!
//! # M3: fleet placement & teardown snapshot-publish (optimization)
//!
//! **M3** layers a *pure performance* optimization onto the M1 handoff and the
//! M2 materialization — correctness is IDENTICAL with or without it, because both
//! additions do nothing more than change what M2's [`agentharborfs_cas::BlobStore::has_blob`]
//! presence-skip finds already present on the target:
//!
//! - **Placement preference.** When migrating within a multi-OS fleet, the server
//!   asks the pluggable [`FleetPlacement`] seam whether any candidate host already
//!   holds the fenced [`agentharborfs_cas::SnapshotId`] (e.g. a synced follower's host).
//!   If one does, that host becomes the *preferred* target so M2's content-addressed
//!   import is a cache hit. This preference is passed to
//!   [`TargetExecutorProvisioner::provision_target`] as `preferred_host`; the
//!   explicit `--executor` pin still wins, and if no host holds the snapshot the
//!   server provisions fresh exactly as in M1 — the migration still succeeds and
//!   M2 fetches+verifies whatever is missing.
//! - **Teardown snapshot-publish.** When the previous leader is torn down, the
//!   server flushes/publishes its final fenced snapshot's blobs into the
//!   content-addressed store via the pluggable [`SnapshotPublisher`] seam, so that
//!   OTHER hosts subsequently recognize the content via `has_blob`. This is the
//!   producer side of the very same presence-skip M2 consumes — it writes the
//!   exact CAS blobs `has_blob` later reports as present. It does NOT add a second
//!   materialization/promotion path.
//!
//! Both seams resolve to the SAME content-addressed `has_blob`/verified-import
//! machinery M2 already implements: placement only influences *which* host M2 runs
//! on (and therefore how much `has_blob` already covers), and the publish only
//! *populates* the CAS the presence-skip reads. There is no parallel fast path.
//!
//! # Account affinity (`RAR4`, `RAR-AREQ6`)
//!
//! Before confirmation the orchestrator reads the session's account handoff
//! from the history it holds (the last `SessionAccountHandoff` the flushed
//! recording carries, FM2 Spec Changes record 20). A recording that carries
//! none is refused there ([`SwitchOsError::RecordingCarriesNoAccountHandoff`],
//! record 22); the handoff is never rebuilt from the session row. It then asks the [`TargetAccountPortability`] seam
//! how each account's credential can reach the target executor, and runs
//! [`ah_rest_api_contract::plan_switch_os_account`]. A `HostBound` associated
//! account refuses the migration **before step 3** (the session stays on its
//! executor, nothing is provisioned) unless `--allow-account-switch` was
//! passed, in which case a policy-permitted alternate is bound, persisted on
//! the session row and recorded as
//! `SessionAccountSwitched(reason = "executor_migration")`. The target lease
//! records the bound account, and the continuation launches on it because the
//! resumed launch re-binds the session's persisted account.

use std::sync::Arc;

use agentharborfs_cas::SnapshotId;
use ah_domain_types::{AccountLineageReason, OperatingSystem};
use ah_local_db::{
    AnyPool, IntendParams, LeaseKind, LeaseState, LeaseStore, TeamId, TenantContext,
};
use ah_rest_api_contract::{
    AccountPortability, SessionEvent, SessionStatus, SwitchOsAccountHandoff, SwitchOsAccountPlan,
    SwitchOsAccountPlanError, SwitchOsTargetAccount, TargetAccountCandidate,
    plan_switch_os_account,
};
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
    ///
    /// `preferred_host` (M3) is the fleet-placement hint: a host the server
    /// determined already holds the fenced snapshot, so launching the new leader
    /// there makes M2's content-addressed import a cache hit. It is a *preference*
    /// only — an explicit `pinned_executor` still wins, and a provisioner is free
    /// to ignore it (correctness is identical either way; it only affects how much
    /// M2 must fetch). When both are `None` the server provisions fresh.
    async fn provision_target(
        &self,
        session_id: &str,
        target_os: OperatingSystem,
        pinned_executor: Option<&str>,
        preferred_host: Option<&str>,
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

/// M3 fleet-placement seam: prefer launching the new leader on a host that
/// already holds the fenced snapshot.
///
/// When migrating within a multi-OS fleet, a synced follower's host may already
/// hold the fenced [`SnapshotId`] (the fleet's continuous sync is exactly what
/// keeps a follower's content-addressed store populated). Launching the new
/// leader there makes M2's `has_blob` presence-skip a cache hit, so little or no
/// content is transferred. This is **only a preference** — it changes how much M2
/// must fetch, never whether the migration is correct.
///
/// Production wires this to the fleet directory (candidate hosts + the
/// content-addressed store each holds); tests supply an in-memory double. The
/// contract is deliberately a `has_blob`-style presence query, so the fast case
/// and M2's import consult the *same* notion of "already present" — there is no
/// separate promotion path.
pub trait FleetPlacement: Send + Sync {
    /// Return the id of a candidate host that already holds the fenced snapshot
    /// `snapshot_id` for `session_id` on `target_os`, or `None` when no such host
    /// is known (in which case the server provisions fresh and M2 fetches whatever
    /// is missing). Implementations resolve this by the same content-addressed
    /// presence check M2 uses (`has_blob` over the snapshot's blobs); they MUST NOT
    /// return a host that does not actually hold the content, because M2 verifies
    /// everything it uses regardless.
    fn preferred_host(
        &self,
        session_id: &str,
        target_os: OperatingSystem,
        snapshot_id: &SnapshotId,
    ) -> Option<String>;
}

/// A placement seam that never expresses a preference: the server always
/// provisions fresh (the M1 behavior). Use when there is no fleet directory to
/// consult; correctness is unaffected (M2 simply fetches everything missing).
pub struct NoFleetPlacement;

impl FleetPlacement for NoFleetPlacement {
    fn preferred_host(
        &self,
        _session_id: &str,
        _target_os: OperatingSystem,
        _snapshot_id: &SnapshotId,
    ) -> Option<String> {
        None
    }
}

/// M3 teardown snapshot-publish seam: flush/publish the previous leader's final
/// fenced snapshot into the content-addressed store so OTHER hosts recognize it
/// via `has_blob`.
///
/// This is the **producer** side of the exact presence-skip M2 consumes: it
/// writes the fenced snapshot's blobs into the shared content-addressed store,
/// which is precisely what makes a later host's `has_blob` report the content as
/// present (turning a future M2 import into a cache hit). It does NOT materialize
/// a working tree and does NOT constitute a second migration path — it only
/// populates the CAS that the one M2 import reads.
///
/// Production wires this to the AgentHarborFS snapshot/blob publish surface; tests
/// supply an in-memory double backed by a real [`agentharborfs_cas::DiskBlobStore`], so
/// the published blobs are the very ones `has_blob` later reports present.
#[async_trait]
pub trait SnapshotPublisher: Send + Sync {
    /// Publish the previous leader's final fenced snapshot (identified by its
    /// content-addressed [`SnapshotId`]) to the content-addressed store during
    /// teardown. Returns the number of blobs published (newly written), which may
    /// be zero when the store already held them. Idempotent.
    async fn publish_fenced_snapshot(
        &self,
        session_id: &str,
        snapshot_id: &SnapshotId,
    ) -> Result<usize, String>;
}

/// A publisher that publishes nothing — the M1 behavior. Use when there is no
/// content-addressed store to flush into; correctness is unaffected (a future
/// migration simply fetches+verifies the content as M2 always would).
pub struct NoSnapshotPublisher;

#[async_trait]
impl SnapshotPublisher for NoSnapshotPublisher {
    async fn publish_fenced_snapshot(
        &self,
        _session_id: &str,
        _snapshot_id: &SnapshotId,
    ) -> Result<usize, String> {
        Ok(0)
    }
}

/// How each account's credential can reach the migration target executor
/// (`specs/Credential-Automation.md` portability model) — consulted before
/// confirmation, only for a session with an `associated_account`.
#[async_trait]
pub trait TargetAccountPortability: Send + Sync {
    /// Classify the accounts the target could run the session on, in
    /// preference order. `pinned_executor` is the `--executor` target when the
    /// request pinned one (a rotating token can be continued only through that
    /// executor's own enrolled lineage).
    async fn target_candidates(
        &self,
        session_id: &str,
        handoff: &SwitchOsAccountHandoff,
        target_os: OperatingSystem,
        pinned_executor: Option<&str>,
    ) -> Result<Vec<TargetAccountCandidate>, String>;
}

/// The production [`TargetAccountPortability`]: classifies the accounts of an
/// Agent Harbor credential registry by their credential kind.
///
/// - `StaticKey` / `LongLivedIssuedToken`: shared vault objects synced
///   fleet-wide, materializable on any executor.
/// - `RotatingToken`: per-executor lineage; materializable only through the
///   pinned target executor's own enrolled lineage (its executor-scoped
///   credential file exists), otherwise `HostBound` (copying a live rotating
///   token would race the source's refresh-token rotation).
/// - `BrowserSession`: `HostBound` — a session bundle is migratable only after
///   its DBSC gate verified it `Migratable`, which the registry does not
///   record, so it is treated conservatively.
///
/// An account that is not `Active` or whose credential has expired is
/// unhealthy. Candidates are ordered by the session's
/// `effective_allowed_accounts` (its `preferred-accounts` order) first.
pub struct RegistryAccountPortability {
    config: ah_credentials::CredentialsConfig,
}

impl RegistryAccountPortability {
    /// Classify the accounts of the registry `config` describes.
    pub fn new(config: ah_credentials::CredentialsConfig) -> Self {
        Self { config }
    }

    /// The registry of this host's Agent Harbor configuration directory
    /// (`$AH_HOME`, else `<config dir>/agent-harbor`).
    pub fn from_environment() -> Result<Self, String> {
        let base = ah_core::ah_base_config_dir()
            .ok_or_else(|| "cannot locate the Agent Harbor configuration directory".to_string())?;
        Ok(Self::new(
            ah_credentials::CredentialsConfig::default().with_base_config_dir(base),
        ))
    }

    fn portability_of(
        &self,
        account: &ah_credentials::Account,
        pinned_executor: Option<&str>,
    ) -> AccountPortability {
        use ah_credentials::kind::CredentialKind;
        let kind = account.credential_kind.unwrap_or(CredentialKind::RotatingToken);
        match kind {
            CredentialKind::StaticKey => AccountPortability::StaticKey,
            CredentialKind::LongLivedIssuedToken => AccountPortability::LongLivedIssuedToken,
            CredentialKind::BrowserSession => AccountPortability::HostBound,
            CredentialKind::RotatingToken => {
                let lineage = pinned_executor
                    .and_then(|executor| ah_credentials::kind::ExecutorId::new(executor).ok())
                    .and_then(|executor| {
                        ah_credentials::storage::scoped_credential_file_path(
                            &self.config,
                            &account.name,
                            &account.agent,
                            kind,
                            Some(&executor),
                            account.encrypted,
                        )
                        .ok()
                    })
                    .is_some_and(|path| path.is_file());
                if lineage {
                    AccountPortability::TargetExecutorLineage
                } else {
                    AccountPortability::HostBound
                }
            }
        }
    }
}

#[async_trait]
impl TargetAccountPortability for RegistryAccountPortability {
    async fn target_candidates(
        &self,
        _session_id: &str,
        handoff: &SwitchOsAccountHandoff,
        _target_os: OperatingSystem,
        pinned_executor: Option<&str>,
    ) -> Result<Vec<TargetAccountCandidate>, String> {
        let registry = ah_credentials::AccountRegistry::new(self.config.clone());
        registry.load().await.map_err(|_| {
            // Never echo the registry source: a TOML diagnostic can quote a
            // secret-bearing line (see `ah_credentials::references`).
            "the credential account registry could not be loaded".to_string()
        })?;
        let now = chrono::Utc::now();
        let mut candidates: Vec<(usize, TargetAccountCandidate)> = registry
            .all_accounts()
            .await
            .into_iter()
            .map(|account| {
                let provider = ah_credentials::routing::ConfiguredAccount::from_account(&account)
                    .provider
                    .map(|p| p.id().to_string());
                let healthy = account.status == ah_credentials::AccountStatus::Active
                    && account.telemetry.expires_at.is_none_or(|expiry| expiry > now);
                let rank = handoff
                    .effective_allowed_accounts
                    .as_ref()
                    .and_then(|allowed| {
                        allowed
                            .iter()
                            .position(|token| ah_domain_types::account_label(token) == account.name)
                    })
                    .unwrap_or(usize::MAX);
                (
                    rank,
                    TargetAccountCandidate {
                        portability: self.portability_of(&account, pinned_executor),
                        account: account.name,
                        provider,
                        healthy,
                    },
                )
            })
            .collect();
        candidates.sort_by_key(|(rank, _)| *rank);
        Ok(candidates.into_iter().map(|(_, candidate)| candidate).collect())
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
    /// The content-addressed identity of the leader's final fenced snapshot
    /// (captured at the migration fence, M2's `FencedSnapshot::snapshot_id`). M3
    /// uses it to (a) ask [`FleetPlacement`] whether any candidate host already
    /// holds it and (b) publish it to the content-addressed store during teardown.
    /// `None` when the fence identity is not known at request time; M3's
    /// optimizations are then skipped and the migration behaves exactly as in M1/M2.
    pub fenced_snapshot_id: Option<SnapshotId>,
    /// `--allow-account-switch`: bind a policy-permitted alternate when the
    /// session's associated account cannot be materialized on the target.
    pub allow_account_switch: bool,
    /// The caller's view of the session's account affinity; it must agree
    /// with the durable record (which is authoritative).
    pub account_handoff: Option<SwitchOsAccountHandoff>,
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
    /// M3 placement: the fleet host the server preferred because it already held
    /// the fenced snapshot (a synced follower's host), when one was found. `None`
    /// means no host held the snapshot (or placement was not consulted) and the
    /// target was provisioned fresh — correctness is identical either way.
    pub preferred_host: Option<String>,
    /// M3 teardown: the number of blobs the previous leader's final fenced
    /// snapshot published into the content-addressed store during teardown, so
    /// other hosts recognize the content via `has_blob`.
    pub published_blobs: usize,
    /// The account the session continues on at the target (`RAR4`), `None`
    /// for a session without a bound account.
    pub target_account: Option<SwitchOsTargetAccount>,
}

/// Failures from carrying out a switch-os handoff.
///
/// The **pre-confirmation** failures ([`Self::Unauthorized`],
/// [`Self::FlushedHistoryNotHeld`],
/// [`Self::RecordingCarriesNoAccountHandoff`], [`Self::AccountAffinity`],
/// [`Self::AccountPortability`]) are raised **before** the session is moved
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
    /// The held, flushed recording of the session carries no account handoff
    /// (one written before recordings carried it, or by no handoff writer),
    /// so the exposure the target would be bound by is unknown
    /// (pre-confirmation, step 2; FM2 Spec Changes record 22). The handoff is not rebuilt from the session row.
    #[error(
        "the recording of session {0} carries no account handoff, so its history exposure is \
         unknown; refusing to migrate it"
    )]
    RecordingCarriesNoAccountHandoff(String),
    /// Provisioning the target executor failed (post-confirmation).
    #[error("failed to provision target executor: {0}")]
    Provision(String),
    /// A durable-lease operation failed.
    #[error("lease operation failed: {0}")]
    Lease(String),
    /// Persisting a lifecycle event / status failed.
    #[error("failed to record switch-os handoff: {0}")]
    Record(String),
    /// Publishing the previous leader's final fenced snapshot to the
    /// content-addressed store during teardown failed (M3, post-confirmation).
    #[error("failed to publish fenced snapshot on teardown: {0}")]
    Publish(String),
    /// The session's associated account cannot follow it to the target
    /// executor (pre-confirmation, `RAR4`): the session stays where it is.
    #[error(transparent)]
    AccountAffinity(#[from] SwitchOsAccountPlanError),
    /// The target account portability could not be established
    /// (pre-confirmation): the migration fails closed.
    #[error("cannot establish the target executor's account portability: {0}")]
    AccountPortability(String),
}

impl From<SwitchOsError> for ServerError {
    fn from(err: SwitchOsError) -> Self {
        match err {
            SwitchOsError::Unauthorized(msg) => ServerError::Forbidden(msg),
            SwitchOsError::FlushedHistoryNotHeld { .. } => ServerError::BadRequest(err.to_string()),
            SwitchOsError::SessionNotFound(id) => ServerError::SessionNotFound(id),
            // A step-2 account refusal: the session's recorded state, not the
            // request, rules the migration out, as for an account that cannot
            // follow it.
            SwitchOsError::AccountAffinity(_)
            | SwitchOsError::RecordingCarriesNoAccountHandoff(_) => {
                ServerError::Conflict(err.to_string())
            }
            SwitchOsError::AccountPortability(_) => {
                ServerError::ServiceUnavailable(err.to_string())
            }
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
    /// Org/Team separation OT5: the active team the switch-os handoff runs under
    /// (`None` ⇒ org-level). Recorded on `instance_leases.team_id` so the lease
    /// carries the real active team instead of the org-id placeholder.
    team: Option<TeamId>,
    policy: Arc<dyn SwitchOsPolicy>,
    provisioner: Arc<dyn TargetExecutorProvisioner>,
    /// M3 fleet-placement seam. Defaults to [`NoFleetPlacement`] (always provision
    /// fresh) so M1/M2 behavior is preserved unless a fleet directory is wired.
    placement: Arc<dyn FleetPlacement>,
    /// M3 teardown snapshot-publish seam. Defaults to [`NoSnapshotPublisher`].
    publisher: Arc<dyn SnapshotPublisher>,
    /// `RAR4` account portability seam, consulted pre-confirmation for a
    /// session with an associated account. `None` until wired; a session with
    /// an account then uses this host's credential registry
    /// ([`RegistryAccountPortability::from_environment`]).
    portability: Option<Arc<dyn TargetAccountPortability>>,
}

impl SwitchOsOrchestrator {
    /// Build an orchestrator over the durable-lease pool, the session store, an
    /// entitlement policy, and the provisioning boundary.
    ///
    /// The M3 fleet-placement and teardown snapshot-publish seams default to the
    /// no-op implementations ([`NoFleetPlacement`] / [`NoSnapshotPublisher`]), so
    /// this constructor yields exactly the M1/M2 behavior. Use
    /// [`Self::with_fleet_optimization`] to wire the M3 optimization.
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
            team: None,
            policy,
            provisioner,
            placement: Arc::new(NoFleetPlacement),
            publisher: Arc::new(NoSnapshotPublisher),
            portability: None,
        }
    }

    /// Wire the account portability seam (`RAR4`).
    pub fn with_account_portability(
        mut self,
        portability: Arc<dyn TargetAccountPortability>,
    ) -> Self {
        self.portability = Some(portability);
        self
    }

    /// Set the active team the handoff runs under (OT5). The team is recorded on
    /// the target session-instance lease's `team_id`. `None` ⇒ org-level.
    pub fn with_team(mut self, team: Option<TeamId>) -> Self {
        self.team = team;
        self
    }

    /// Enable the M3 optimization by wiring the fleet-placement preference and the
    /// teardown snapshot-publish. Purely a performance path: it changes which host
    /// M2 runs on (and how much its `has_blob` presence-skip already covers) and
    /// populates the content-addressed store on teardown; it does not change the
    /// migration's correctness.
    pub fn with_fleet_optimization(
        mut self,
        placement: Arc<dyn FleetPlacement>,
        publisher: Arc<dyn SnapshotPublisher>,
    ) -> Self {
        self.placement = placement;
        self.publisher = publisher;
        self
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

        // --- (2) Account affinity (pre-confirmation, RAR4) --------------------
        // Decide which account the target continues on BEFORE step 3: a
        // HostBound associated account without --allow-account-switch fails
        // the migration here, leaving the session on its current executor.
        let account_plan = self.plan_account(&request).await?;

        // ==== CONFIRMATION POINT ==============================================
        // From here on the switch is accepted; recovery is the server's
        // responsibility via the standard lease/continuation paths.

        // --- (2) Local agent exits cleanly; session transitions to Dormant ----
        self.transition_to_dormant(&request.session_id).await?;

        // --- (M3) Fleet placement: prefer a host that already holds the fence --
        // When a pin is present it is authoritative; otherwise ask the placement
        // seam whether a candidate host (e.g. a synced follower's host) already
        // holds the fenced snapshot, so M2's content-addressed import is a cache
        // hit. A `None` result means provision fresh — the migration still
        // succeeds and M2 fetches+verifies whatever is missing (identical result).
        let preferred_host = self.resolve_preferred_host(&request);

        // --- (3) Provision the target-OS executor (fresh, pinned, or preferred) -
        let target = self
            .provisioner
            .provision_target(
                &request.session_id,
                request.target_os,
                request.pinned_executor.as_deref(),
                preferred_host.as_deref(),
            )
            .await
            .map_err(SwitchOsError::Provision)?;

        // Record a durable session_instance lease for the fresh target via the
        // standard I1 (intend) → mark_running path, linking the enrolled
        // executor id, exactly like the VM-session launch lease lifecycle.
        let target_lease_id = format!("switch-os-{}-{}", request.session_id, target.executor_id);
        self.intend_target_lease(&target_lease_id, &request, &target, &account_plan)
            .await?;

        // --- (3 / M3) Retire the OLD lease + publish its final fenced snapshot -
        // Retirement drives the standard teardown; the M3 publish flushes the
        // previous leader's final fenced snapshot into the content-addressed store
        // so other hosts recognize it via `has_blob` on a future migration.
        let retired_source_lease_id = self.retire_source_lease(&request).await?;
        let published_blobs = self.publish_fenced_snapshot_on_teardown(&request).await?;

        // --- (3/RAR4) Rebind the session when an alternate was authorized ----
        if account_plan.switches_account() {
            self.record_account_switch(&request, &account_plan).await?;
        }

        // --- (4) Emit the session-leadership-migration event ------------------
        self.emit_migration_event(&request, &target, &account_plan).await?;

        Ok(SwitchOsOutcome {
            session_id: request.session_id.clone(),
            source_executor: request.source_executor.clone(),
            target_os: request.target_os,
            target_executor: target.executor_id,
            flushed_seq: request.flushed_seq,
            target_lease_id,
            retired_source_lease_id,
            preferred_host,
            published_blobs,
            target_account: account_plan.target,
        })
    }

    /// The session's account handoff (`RAR4`): the one its flushed recording
    /// carries. A recording that carries none is refused
    /// ([`SwitchOsError::RecordingCarriesNoAccountHandoff`]).
    async fn recorded_handoff(
        &self,
        session_id: &str,
    ) -> Result<SwitchOsAccountHandoff, SwitchOsError> {
        // FM2 Spec Changes record 20 (`specs/Session-Leadership-Migration.md`
        // § Migration Flow, steps 1 and 6): the handoff the flushed recording
        // carries, read from the same held history the confirmation gate
        // checked.
        let held = self
            .session_store
            .get_session_events(session_id)
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))?;
        // FM2 Spec Changes record 22: a recording without a handoff is no
        // source of the exposure, and nothing else stands in for it.
        ah_rest_api_contract::replay_account_handoff(&held)
            .ok_or_else(|| SwitchOsError::RecordingCarriesNoAccountHandoff(session_id.to_string()))
    }

    /// Plan the target's account before confirmation (`RAR4`).
    async fn plan_account(
        &self,
        request: &SwitchOsRequest,
    ) -> Result<SwitchOsAccountPlan, SwitchOsError> {
        let recorded = self.recorded_handoff(&request.session_id).await?;
        let candidates = if recorded.associated_account.is_some() {
            let portability: Arc<dyn TargetAccountPortability> = match &self.portability {
                Some(portability) => portability.clone(),
                None => Arc::new(
                    RegistryAccountPortability::from_environment()
                        .map_err(SwitchOsError::AccountPortability)?,
                ),
            };
            portability
                .target_candidates(
                    &request.session_id,
                    &recorded,
                    request.target_os,
                    request.pinned_executor.as_deref(),
                )
                .await
                .map_err(SwitchOsError::AccountPortability)?
        } else {
            Vec::new()
        };
        Ok(plan_switch_os_account(
            &recorded,
            request.account_handoff.as_ref(),
            &candidates,
            request.allow_account_switch,
        )?)
    }

    /// Persist an `--allow-account-switch` rebinding on the session row and
    /// record `SessionAccountSwitched(reason = "executor_migration")`.
    async fn record_account_switch(
        &self,
        request: &SwitchOsRequest,
        plan: &SwitchOsAccountPlan,
    ) -> Result<(), SwitchOsError> {
        let Some(target) = plan.target.as_ref() else {
            return Ok(());
        };
        let at = now_millis();
        ah_local_db::SessionStore::new(&self.pool, &self.tenant)
            .record_account_switch(
                &request.session_id,
                &target.account,
                target.provider.as_deref(),
                AccountLineageReason::ExecutorMigration,
                at,
            )
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))?;
        if let Some(event) = plan.account_switched_event(at) {
            self.session_store
                .add_session_event(&request.session_id, event)
                .await
                .map_err(|e| SwitchOsError::Record(e.to_string()))?;
        }
        Ok(())
    }

    /// M3 placement: resolve the preferred target host. An explicit `--executor`
    /// pin is authoritative and suppresses the preference (the operator asked for a
    /// specific machine). Otherwise, when the fenced snapshot identity is known,
    /// ask the [`FleetPlacement`] seam whether a candidate host already holds it.
    fn resolve_preferred_host(&self, request: &SwitchOsRequest) -> Option<String> {
        if request.pinned_executor.is_some() {
            return None;
        }
        let snapshot_id = request.fenced_snapshot_id.as_ref()?;
        self.placement
            .preferred_host(&request.session_id, request.target_os, snapshot_id)
    }

    /// M3 teardown: publish the previous leader's final fenced snapshot to the
    /// content-addressed store so other hosts recognize it via `has_blob`. A no-op
    /// when the fence identity is unknown or the default [`NoSnapshotPublisher`] is
    /// wired. This only populates the CAS the M2 presence-skip reads — it is not a
    /// second materialization path.
    async fn publish_fenced_snapshot_on_teardown(
        &self,
        request: &SwitchOsRequest,
    ) -> Result<usize, SwitchOsError> {
        let Some(snapshot_id) = request.fenced_snapshot_id.as_ref() else {
            return Ok(0);
        };
        self.publisher
            .publish_fenced_snapshot(&request.session_id, snapshot_id)
            .await
            .map_err(SwitchOsError::Publish)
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
        account_plan: &SwitchOsAccountPlan,
    ) -> Result<(), SwitchOsError> {
        let store = LeaseStore::new(&self.pool);
        store
            .intend(&IntendParams {
                lease_id: lease_id.to_string(),
                org_id: self.tenant.org_id().as_str().to_string(),
                // OT5: record the REAL active team on the lease, or NULL for an
                // org-level handoff. `instance_leases.team_id` is now fully
                // nullable (NULL ⇒ org-level), so we no longer overload it with
                // the org id — the org is carried by `org_id` alone.
                team_id: self.team.as_ref().map(|t| t.as_str().to_string()),
                orchestrator: target.orchestrator.clone(),
                lease_kind: LeaseKind::SessionInstance,
                session_id: Some(request.session_id.clone()),
                session_group_id: None,
                shard_id: None,
                region: None,
                // The target OS and the account the new leader is bound to
                // (with its portability), so the lease records which account
                // the target was provisioned for.
                attributes: Some(
                    account_plan.target_lease_attributes(request.target_os).to_string(),
                ),
                expires_at: None,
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
        account_plan: &SwitchOsAccountPlan,
    ) -> Result<(), SwitchOsError> {
        let mut event = SessionEvent::session_leadership_migrated(
            request.source_executor.clone().unwrap_or_default(),
            target.executor_id.clone(),
            os_str(request.target_os),
            request.flushed_seq,
            now_millis(),
        );
        if let SessionEvent::SessionLeadershipMigrated(migrated) = &mut event {
            migrated.associated_account =
                account_plan.handoff.associated_account.as_ref().map(|a| a.as_bytes().to_vec());
        }
        self.session_store
            .add_session_event(&request.session_id, event)
            .await
            .map_err(|e| SwitchOsError::Record(e.to_string()))
    }
}

/// Wire form of an [`OperatingSystem`] used in the migration event and lease
/// attributes.
fn os_str(os: OperatingSystem) -> &'static str {
    ah_rest_api_contract::switch_os::os_wire_name(os)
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
