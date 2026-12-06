// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A person's decision on a sudo or egress request a session's launcher
//! parked (`specs/Sandboxing/Sudo-Broker.md` § Approval transport): the
//! decision routes (`POST /sessions/{id}/sudo-approvals/{rid}/decision`,
//! `…/domain-approvals/{rid}/decision`) send it, on the server that runs the
//! session, down to the session's recorder, which hands it to the launcher's
//! broker over the gate link.
//!
//! A request is decided only while it is parked: its `approval_required`
//! event is in the session's timeline and neither an `ah.gate.decided`
//! observation nor the end of the launcher's execution has taken it out
//! ([`crate::inbox::WaitFold::gates`]). Any other answers `404`, and nothing
//! is sent. A `200` means the decision was handed on toward the broker, which
//! acts on the first decision it gets. The transient credential travels only
//! with an approval, and is never logged.

use ah_core::task_manager_wire::GateDecisionPayload;
use ah_rest_api_contract::InboxSecurityGate;
use ah_rest_api_contract::domain::{
    DomainDecision, DomainPolicyScope, ResolveDomainApprovalRequest,
};
use ah_rest_api_contract::sudo::{ResolveSudoApprovalRequest, SudoDecision, SudoPolicyScope};

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The wire verdict and scope of a decision: 0 allow, 1 deny, 2 allow and
/// persist, 3 deny and persist; scope 0 session, 1 user, 2 project, 3
/// organization.
fn verdict(persist: Option<(bool, u8)>, allow: bool) -> (u8, u8) {
    match persist {
        None if allow => (0, 0),
        None => (1, 0),
        Some((true, scope)) => (2, scope),
        Some((false, scope)) => (3, scope),
    }
}

/// The decision a `POST …/sudo-approvals/{request_id}/decision` sends down.
pub fn sudo_decision(request_id: u64, body: &ResolveSudoApprovalRequest) -> GateDecisionPayload {
    let scope = |scope: &SudoPolicyScope| match scope {
        SudoPolicyScope::Session => 0,
        SudoPolicyScope::User => 1,
        SudoPolicyScope::Project => 2,
        SudoPolicyScope::Organization => 3,
    };
    let (verdict, scope) = match &body.decision {
        SudoDecision::Allow => verdict(None, true),
        SudoDecision::Deny => verdict(None, false),
        SudoDecision::AllowPersist { scope: s } => verdict(Some((true, scope(s))), true),
        SudoDecision::DenyPersist { scope: s } => verdict(Some((false, scope(s))), false),
    };
    GateDecisionPayload {
        gate: b"sudo".to_vec(),
        request_id,
        verdict,
        scope,
        // The credential arms the fallback backend for an approval; a refusal
        // never carries it.
        has_credential: body.credential.is_some() && matches!(verdict, 0 | 2),
        credential: body
            .credential
            .clone()
            .filter(|_| matches!(verdict, 0 | 2))
            .unwrap_or_default()
            .into_bytes(),
    }
}

/// The decision a `POST …/domain-approvals/{request_id}/decision` sends down.
pub fn domain_decision(
    request_id: u64,
    body: &ResolveDomainApprovalRequest,
) -> GateDecisionPayload {
    let scope = |scope: &DomainPolicyScope| match scope {
        DomainPolicyScope::Session => 0,
        DomainPolicyScope::User => 1,
        DomainPolicyScope::Project => 2,
        DomainPolicyScope::Organization => 3,
    };
    let (verdict, scope) = match &body.decision {
        DomainDecision::Allow => verdict(None, true),
        DomainDecision::Deny => verdict(None, false),
        DomainDecision::AllowPersist { scope: s } => verdict(Some((true, scope(s))), true),
        DomainDecision::DenyPersist { scope: s } => verdict(Some((false, scope(s))), false),
    };
    GateDecisionPayload {
        gate: b"egress".to_vec(),
        request_id,
        verdict,
        scope,
        has_credential: false,
        credential: Vec::new(),
    }
}

/// Whether `session_id`'s launcher has the request `gate`/`request_id`
/// parked, by the session's timeline alone: its stored row may lag (a status
/// a daemon marked before the recorder reconnected, or a session that exists
/// only as a recording), and a request whose recorder is gone fails at
/// delivery instead.
async fn parked(
    state: &AppState,
    session_id: &str,
    gate: InboxSecurityGate,
    request_id: u64,
) -> bool {
    let load = || async {
        crate::handlers::sessions::load_session_history(
            state.session_store.as_ref(),
            state.config.recordings_dir.as_deref(),
            session_id,
        )
        .await
    };
    state
        .inbox
        .gates(session_id, load)
        .await
        .iter()
        .any(|parked| parked.gate == gate && parked.request_id == request_id)
}

/// Send `decision` on the request `gate`/`request_id` that `session_id`'s
/// launcher parked down to the session's recorder, on this server, which
/// runs the session. `404` when the request is not parked; `503` when the
/// session's recorder cannot be reached.
pub async fn decide_here(
    state: &AppState,
    session_id: &str,
    gate: InboxSecurityGate,
    request_id: u64,
    decision: GateDecisionPayload,
) -> ServerResult<()> {
    let name = match gate {
        InboxSecurityGate::Sudo => "sudo",
        InboxSecurityGate::Egress => "egress",
    };
    if !parked(state, session_id, gate, request_id).await {
        return Err(ServerError::NotFound(format!(
            "no pending {name} approval with id {request_id} for session {session_id}"
        )));
    }
    let Some(controller) = state.task_controller.as_ref() else {
        return Err(ServerError::ServiceUnavailable(format!(
            "this server runs no recorder for session {session_id}"
        )));
    };
    controller.deliver_gate_decision(session_id, decision).await.map_err(|error| {
        ServerError::ServiceUnavailable(format!(
            "the {name} decision could not reach session {session_id}'s recorder: {error:#}"
        ))
    })
}
