// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authorization of a session continuation request (Agent Session
//! Supervision §7.2, SS-13).
//!
//! Every continuation operation stores an authenticated [`Initiator`]. Who
//! initiated it changes three things only: how the request is authorized,
//! how it is attributed, and whether policy parks it for approval. It changes
//! no obligation transition after admission (§7.2, and §14 invariant 13).
//!
//! [`authorize_continuation`] is that decision, as a pure function:
//!
//! - A developer, manager or policy request is authorized by the session
//!   control and placement grant the caller's authorization layer already
//!   checked; the decision records the grant's id
//!   ([`RequestAuthority::SessionControlGrant`]).
//! - An agent request is authorized by a session-scoped, epoch-bound
//!   [`AgentRequestCapability`]: possession of the session id is not
//!   authority. The capability requests only for its own current session and
//!   execution epoch, and the target may not change any dimension of the
//!   authority it was granted ([`ProfileAuthority`]: the sandbox, approval,
//!   tool, network, filesystem, secret and resource policies and the provider
//!   account) or the executor trust domain. Each policy is held as a digest,
//!   so a narrowing cannot be told from a widening; any change is refused as
//!   an expansion.
//! - An in-bounds request is admitted, or parked as `approval_required` when
//!   the [`ContinuationApprovalPolicy`] names its initiator kind and
//!   operation kind.
//!
//! The decision names the operation state an admitted request enters
//! ([`AuthorizationDecision::admitted_state`]). From there on, the
//! coordinator and the obligation store treat developer- and agent-originated
//! operations identically.

use serde::{Deserialize, Serialize};

use super::{
    ContinuationOperationKind, ContinuationOperationState, Initiator, InitiatorKind,
    TargetExecutionProfile, validate_initiator,
};

/// One dimension of the authority a session holds (§7.2: sandbox,
/// credentials, privilege, spend, network, tools, executor trust domain, data
/// access).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorityDimension {
    Sandbox,
    /// Privilege: what the agent may do without asking.
    Approval,
    Tools,
    Network,
    /// Data access.
    Filesystem,
    /// Credentials.
    Secrets,
    /// Spend and resource limits.
    Resources,
    /// The provider account the agent's model calls are billed to.
    ProviderAccount,
    ExecutorTrustDomain,
}

/// The authority an execution profile carries, as digests of its policies
/// and the provider account reference. A launch capsule and a target
/// execution profile both carry these fields.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileAuthority {
    pub sandbox_policy_digest: String,
    pub approval_policy_digest: String,
    pub tool_policy_digest: String,
    pub network_policy_digest: String,
    pub filesystem_policy_digest: String,
    pub secret_policy_digest: String,
    pub resource_policy_digest: String,
    pub provider_account_reference: Option<String>,
}

impl ProfileAuthority {
    /// The authority a target execution profile asks for.
    pub fn of_target(profile: &TargetExecutionProfile) -> Self {
        Self {
            sandbox_policy_digest: profile.sandbox_policy_digest.clone(),
            approval_policy_digest: profile.approval_policy_digest.clone(),
            tool_policy_digest: profile.tool_policy_digest.clone(),
            network_policy_digest: profile.network_policy_digest.clone(),
            filesystem_policy_digest: profile.filesystem_policy_digest.clone(),
            secret_policy_digest: profile.secret_policy_digest.clone(),
            resource_policy_digest: profile.resource_policy_digest.clone(),
            provider_account_reference: profile.provider_account_reference.clone(),
        }
    }

    /// The dimensions in which `self` differs from `granted`, in a stable
    /// order. A policy digest cannot say whether a change narrows or widens,
    /// so every difference counts.
    pub fn changes_from(&self, granted: &Self) -> Vec<AuthorityDimension> {
        [
            (
                AuthorityDimension::Sandbox,
                self.sandbox_policy_digest == granted.sandbox_policy_digest,
            ),
            (
                AuthorityDimension::Approval,
                self.approval_policy_digest == granted.approval_policy_digest,
            ),
            (
                AuthorityDimension::Tools,
                self.tool_policy_digest == granted.tool_policy_digest,
            ),
            (
                AuthorityDimension::Network,
                self.network_policy_digest == granted.network_policy_digest,
            ),
            (
                AuthorityDimension::Filesystem,
                self.filesystem_policy_digest == granted.filesystem_policy_digest,
            ),
            (
                AuthorityDimension::Secrets,
                self.secret_policy_digest == granted.secret_policy_digest,
            ),
            (
                AuthorityDimension::Resources,
                self.resource_policy_digest == granted.resource_policy_digest,
            ),
            (
                AuthorityDimension::ProviderAccount,
                self.provider_account_reference == granted.provider_account_reference,
            ),
        ]
        .into_iter()
        .filter_map(|(dimension, same)| (!same).then_some(dimension))
        .collect()
    }
}

/// The session-scoped, epoch-bound capability supplied to an agent's current
/// execution (§7.2). It is held as a stable reference; the bearer secret that
/// authenticated it is never part of this record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRequestCapability {
    pub capability_id: String,
    pub session_id: String,
    pub execution_epoch: u64,
    /// The authority the session's current execution was granted.
    pub granted: ProfileAuthority,
    pub executor_trust_domain: String,
}

/// What authorizes a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "authority", rename_all = "snake_case")]
pub enum RequestAuthority {
    /// The normal session-control and placement grant of a developer,
    /// manager or policy principal, already checked by the caller's
    /// authorization layer.
    SessionControlGrant { grant_id: String },
    /// An agent's session-scoped capability.
    AgentCapability {
        capability: Box<AgentRequestCapability>,
    },
}

impl RequestAuthority {
    /// The stable reference the decision records.
    pub fn reference(&self) -> &str {
        match self {
            Self::SessionControlGrant { grant_id } => grant_id,
            Self::AgentCapability { capability } => &capability.capability_id,
        }
    }
}

/// One rule of a continuation approval policy: requests of this initiator
/// kind and operation kind are parked for the owner's approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRule {
    pub initiator_kind: InitiatorKind,
    pub operation_kind: ContinuationOperationKind,
}

/// The policy that admits in-bounds requests or parks them for approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinuationApprovalPolicy {
    pub policy_digest: String,
    pub approval_required: Vec<ApprovalRule>,
}

impl ContinuationApprovalPolicy {
    fn requires_approval(&self, initiator: InitiatorKind, kind: ContinuationOperationKind) -> bool {
        self.approval_required
            .iter()
            .any(|rule| rule.initiator_kind == initiator && rule.operation_kind == kind)
    }
}

/// Everything [`authorize_continuation`] reads.
#[derive(Debug, Clone, Copy)]
pub struct ContinuationAuthorizationRequest<'a> {
    pub initiator: &'a Initiator,
    pub authority: &'a RequestAuthority,
    pub operation_kind: ContinuationOperationKind,
    pub source_session_id: &'a str,
    pub source_execution_epoch: u64,
    pub target_profile: &'a TargetExecutionProfile,
    /// The trust domain of the resolved target executor; `None` keeps the
    /// session's current executor.
    pub target_executor_trust_domain: Option<&'a str>,
    pub policy: &'a ContinuationApprovalPolicy,
}

/// Why a request is refused (never admitted, never parked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refusal", rename_all = "snake_case")]
pub enum AuthorizationRefusal {
    /// The initiator record is incomplete.
    InvalidInitiator { reason: String },
    /// An agent request without an agent capability, or another principal
    /// presenting one.
    AuthorityKindMismatch,
    /// The initiator, or the capability, belongs to another session than the
    /// one the request continues.
    SessionMismatch,
    /// The capability was issued for another execution epoch.
    CapabilityEpochStale {
        capability_epoch: u64,
        source_epoch: u64,
    },
    /// The target changes authority the capability does not grant.
    AuthorityExpansion { dimensions: Vec<AuthorityDimension> },
}

/// The outcome of one authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum AuthorizationOutcome {
    Admitted,
    ApprovalRequired,
    Rejected { refusal: AuthorizationRefusal },
}

/// The durable authorization decision of one request (§7.2, §7.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizationDecision {
    pub decision_id: String,
    pub initiator: Initiator,
    /// The grant or capability id that authorized the request.
    pub authority_reference: String,
    pub policy_digest: String,
    pub outcome: AuthorizationOutcome,
}

impl AuthorizationDecision {
    /// The operation state an admitted request enters: `preflight` when it
    /// is admitted, `approval_required` when it is parked, and none when it
    /// is refused.
    pub fn admitted_state(&self) -> Option<ContinuationOperationState> {
        match self.outcome {
            AuthorizationOutcome::Admitted => Some(ContinuationOperationState::Preflight),
            AuthorizationOutcome::ApprovalRequired => {
                Some(ContinuationOperationState::ApprovalRequired)
            }
            AuthorizationOutcome::Rejected { .. } => None,
        }
    }
}

/// Decide whether a continuation request is admitted, parked or refused
/// (module documentation).
pub fn authorize_continuation(
    decision_id: impl Into<String>,
    request: ContinuationAuthorizationRequest<'_>,
) -> AuthorizationDecision {
    let outcome = match authority_check(&request) {
        Err(refusal) => AuthorizationOutcome::Rejected { refusal },
        Ok(())
            if request.policy.requires_approval(request.initiator.kind, request.operation_kind) =>
        {
            AuthorizationOutcome::ApprovalRequired
        }
        Ok(()) => AuthorizationOutcome::Admitted,
    };
    AuthorizationDecision {
        decision_id: decision_id.into(),
        initiator: request.initiator.clone(),
        authority_reference: request.authority.reference().to_string(),
        policy_digest: request.policy.policy_digest.clone(),
        outcome,
    }
}

fn authority_check(
    request: &ContinuationAuthorizationRequest<'_>,
) -> Result<(), AuthorizationRefusal> {
    validate_initiator(request.initiator).map_err(|error| {
        AuthorizationRefusal::InvalidInitiator {
            reason: error.to_string(),
        }
    })?;
    let is_agent = request.initiator.kind == InitiatorKind::Agent;
    match (is_agent, request.authority) {
        (false, RequestAuthority::SessionControlGrant { grant_id }) => {
            if grant_id.trim().is_empty() {
                return Err(AuthorizationRefusal::InvalidInitiator {
                    reason: "the session control grant has no id".to_string(),
                });
            }
            Ok(())
        }
        (true, RequestAuthority::AgentCapability { capability }) => {
            agent_capability_check(request, capability)
        }
        _ => Err(AuthorizationRefusal::AuthorityKindMismatch),
    }
}

/// §7.2: the capability requests only for its own current session and
/// cannot expand any authority dimension.
fn agent_capability_check(
    request: &ContinuationAuthorizationRequest<'_>,
    capability: &AgentRequestCapability,
) -> Result<(), AuthorizationRefusal> {
    if capability.capability_id.trim().is_empty() {
        return Err(AuthorizationRefusal::InvalidInitiator {
            reason: "the agent capability has no id".to_string(),
        });
    }
    if request.initiator.session_id.as_deref() != Some(request.source_session_id)
        || capability.session_id != request.source_session_id
    {
        return Err(AuthorizationRefusal::SessionMismatch);
    }
    if capability.execution_epoch != request.source_execution_epoch {
        return Err(AuthorizationRefusal::CapabilityEpochStale {
            capability_epoch: capability.execution_epoch,
            source_epoch: request.source_execution_epoch,
        });
    }
    let mut dimensions =
        ProfileAuthority::of_target(request.target_profile).changes_from(&capability.granted);
    if request
        .target_executor_trust_domain
        .is_some_and(|domain| domain != capability.executor_trust_domain)
    {
        dimensions.push(AuthorityDimension::ExecutorTrustDomain);
    }
    if dimensions.is_empty() {
        Ok(())
    } else {
        Err(AuthorizationRefusal::AuthorityExpansion { dimensions })
    }
}
