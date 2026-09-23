// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M10: who may attach to a terminal, and how a refusal reads.
//!
//! The endpoint is `WS /api/v1/sessions/{id}/terminal`, but the decisions below
//! are not about WebSockets. They are about a permission split that is easy to
//! state and easy to get subtly wrong — watching is not controlling — and about
//! refusals that tell the user something they can act on.
//!
//! See [Executor-Enrollment.md](../../../specs/Executor-Enrollment.md) §3.4.1
//! and [REST-Service/API.md](../../../specs/REST-Service/API.md).

use crate::attach::AttachMode;

/// The verb that grants control of a terminal.
pub const VERB_ATTACH_TERMINAL: &str = "executor.attach_terminal";

/// The verb that grants observation.
pub const VERB_READ_LOGS: &str = "executor.read_logs";

/// What an attach request was answered with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachDecision {
    /// Allowed, at this mode. May be narrower than requested? No — a request
    /// for `rw` without the verb is REFUSED rather than quietly downgraded to
    /// `ro`: silently handing someone a read-only terminal they believe they
    /// can type into is worse than telling them no.
    Allow {
        mode: AttachMode,
        verb: &'static str,
    },
    /// Refused, with the reason a client renders and the log records.
    Deny(AttachDenial),
}

/// Why an attach was refused, in the shape the HTTP layer maps to a status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachDenial {
    /// 404 — no such session for this principal. Deliberately the same answer
    /// a cross-tenant probe gets, so session ids cannot be enumerated by
    /// comparing "not found" against "forbidden".
    SessionNotFound,
    /// 409 — the session exists but has no live execution to attach to.
    NoLiveExecution,
    /// 403 — the principal may watch but not control, or neither.
    AttachForbidden { required: &'static str },
    /// 503 — the executor is not reachable. Names the machine and when it was
    /// last seen, because "try again later" without either is unactionable.
    ExecutorUnreachable {
        device_name: String,
        last_seen_ms: Option<u64>,
    },
}

impl AttachDenial {
    /// The HTTP status this denial maps to.
    pub fn status(&self) -> u16 {
        match self {
            Self::SessionNotFound => 404,
            Self::NoLiveExecution => 409,
            Self::AttachForbidden { .. } => 403,
            Self::ExecutorUnreachable { .. } => 503,
        }
    }

    /// The machine-readable code, which is what a client matches on.
    pub fn code(&self) -> &'static str {
        match self {
            Self::SessionNotFound => "session_not_found",
            Self::NoLiveExecution => "no_live_execution",
            Self::AttachForbidden { .. } => "attach_forbidden",
            Self::ExecutorUnreachable { .. } => "executor_unreachable",
        }
    }

    /// The sentence a human reads.
    pub fn message(&self) -> String {
        match self {
            Self::SessionNotFound => "No such session.".to_owned(),
            Self::NoLiveExecution => {
                "That session has no running execution to attach to.".to_owned()
            }
            Self::AttachForbidden { required } => {
                format!("You do not have `{required}` on this executor.")
            }
            Self::ExecutorUnreachable {
                device_name,
                last_seen_ms,
            } => match last_seen_ms {
                Some(ms) => {
                    format!("{device_name} is not reachable right now (last seen {ms} ms ago).")
                }
                None => format!("{device_name} is not reachable right now."),
            },
        }
    }
}

/// What the caller is known to be allowed to do.
#[derive(Clone, Debug, Default)]
pub struct AttachGrants {
    pub attach_terminal: bool,
    pub read_logs: bool,
}

/// The session being attached to, as authorization sees it.
#[derive(Clone, Debug)]
pub struct AttachTarget {
    /// The tenant that owns the session.
    pub org_id: String,
    pub has_live_execution: bool,
    /// `None` when the recorder is local to this server process.
    pub executor: Option<TargetExecutor>,
}

#[derive(Clone, Debug)]
pub struct TargetExecutor {
    pub device_name: String,
    pub reachable: bool,
    pub last_seen_ms: Option<u64>,
}

/// Decide one attach request.
///
/// Order matters and is deliberate. Tenancy is checked FIRST and answered as
/// `SessionNotFound`, so a principal in another tenant learns nothing about
/// whether the id exists — a `403` there would confirm it. Reachability is
/// checked LAST, after permission, so an unauthorized caller cannot use the
/// error to probe which machines are online.
pub fn decide(
    requested: AttachMode,
    caller_org_id: &str,
    target: &AttachTarget,
    grants: &AttachGrants,
) -> AttachDecision {
    if caller_org_id != target.org_id {
        return AttachDecision::Deny(AttachDenial::SessionNotFound);
    }

    // Watching is not controlling. `rw` needs the control verb; `ro` needs only
    // the observation one, so a dashboard that may read logs may also watch a
    // terminal without being able to type into it.
    let (needed, held) = match requested {
        AttachMode::ReadWrite => (VERB_ATTACH_TERMINAL, grants.attach_terminal),
        AttachMode::ReadOnly => (VERB_READ_LOGS, grants.read_logs),
    };
    if !held {
        return AttachDecision::Deny(AttachDenial::AttachForbidden { required: needed });
    }

    if !target.has_live_execution {
        return AttachDecision::Deny(AttachDenial::NoLiveExecution);
    }

    if let Some(executor) = &target.executor {
        if !executor.reachable {
            return AttachDecision::Deny(AttachDenial::ExecutorUnreachable {
                device_name: executor.device_name.clone(),
                last_seen_ms: executor.last_seen_ms,
            });
        }
    }

    AttachDecision::Allow {
        mode: requested,
        verb: needed,
    }
}

/// Whether this decision must be written to `policy_decision_log`.
///
/// Every attach, allowed or denied. An audit trail that recorded only refusals
/// would answer "who was turned away" but not "who got in", which is the
/// question that matters after an incident.
pub fn is_auditable(_decision: &AttachDecision) -> bool {
    true
}
