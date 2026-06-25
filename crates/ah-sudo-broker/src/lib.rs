// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Policy engine for the configurable sudo broker.
//!
//! This crate is the trusted core that decides whether a privileged invocation
//! made by an (untrusted) agent may run. It mirrors the design in
//! `specs/Public/Sandboxing/Sudo-Broker.md`.
//!
//! The engine is deliberately transport-agnostic: it operates on a normalized
//! [`SudoInvocation`] and returns a [`PolicyOutcome`]. Wiring it to a socket,
//! the approval bus, or the privileged daemon happens in later milestones.
//!
//! Security posture: **deny by default**. The engine parses front-end flags
//! itself (rather than trusting argv shape), canonicalizes the target program,
//! and refuses shell-wrapper injection unless the allowlist pattern explicitly
//! permits it.

#![forbid(unsafe_code)]

mod parse;
mod policy;

pub use parse::{ParseError, RawInvocation, parse_invocation};
pub use policy::{PolicyEngine, PolicyError};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The elevation front-end an agent reached for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ElevationKind {
    /// POSIX `sudo`.
    Sudo,
    /// Windows `runas`.
    Runas,
    /// Windows 11 `sudo.exe`.
    WindowsSudo,
    /// An explicit `ah agent request-sudo` grant request.
    RequestSudo,
}

/// The identity a privileged command should run as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunAsIdentity {
    /// The platform superuser (`root` / `Administrator`).
    Root,
    /// A named user (e.g. `sudo -u postgres`, `runas /user:svc`).
    User(String),
}

impl RunAsIdentity {
    /// Human-readable identity for display in approval UIs and audit logs.
    pub fn display(&self) -> &str {
        match self {
            RunAsIdentity::Root => "root",
            RunAsIdentity::User(u) => u,
        }
    }
}

/// Verified credentials of the process that made the request.
///
/// Populated by the transport layer from `SO_PEERCRED` / `getpeereid` / a
/// Windows token SID — never from anything the agent self-reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerIdentity {
    /// POSIX uid, or `None` on platforms where a SID is used instead.
    pub uid: Option<u32>,
    /// POSIX gid.
    pub gid: Option<u32>,
    /// Windows token SID string, when applicable.
    pub sid: Option<String>,
}

impl PeerIdentity {
    /// A peer is verifiable if the transport could attach at least one
    /// authenticated identity field.
    pub fn is_verified(&self) -> bool {
        self.uid.is_some() || self.sid.is_some()
    }
}

/// A normalized privileged invocation, ready for policy evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SudoInvocation {
    /// Which elevation front-end produced this invocation.
    pub front_end: ElevationKind,
    /// Resolved absolute path of the target program (argv[0] after flag strip).
    pub program: PathBuf,
    /// Full argv of the target program (argv[0] == program file name).
    pub argv: Vec<String>,
    /// Identity the command would run as.
    pub run_as: RunAsIdentity,
    /// Working directory of the requesting process.
    pub cwd: PathBuf,
    /// Verified peer credentials.
    pub peer: PeerIdentity,
}

impl SudoInvocation {
    /// The canonical command string used for allowlist matching and display:
    /// the resolved program path followed by its arguments, shell-quoted.
    pub fn canonical_command(&self) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(self.argv.len());
        parts.push(self.program.to_string_lossy().into_owned());
        for arg in self.argv.iter().skip(1) {
            parts.push(arg.clone());
        }
        shlex::try_join(parts.iter().map(|s| s.as_str())).unwrap_or_else(|_| parts.join(" "))
    }
}

/// The scope at which a decision is persisted. Mirrors the sandbox
/// `ah-sandbox-supervisor-proto::PolicyScope` vocabulary so the same approval
/// UI can render sudo decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PolicyScope {
    /// Valid only for the current session.
    Session,
    /// Persisted per-user across sessions.
    User,
    /// Persisted per-project.
    Project,
    /// Persisted organization-wide (lowest priority).
    Organization,
}

/// A decision about a privileged invocation. Mirrors
/// `ah-sandbox-supervisor-proto::Decision`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    /// Allow this exact invocation once; do not persist.
    Allow,
    /// Refuse this invocation once; do not persist.
    Deny,
    /// Allow and persist the approval at the given scope.
    AllowPersist {
        /// Scope at which to persist this approval.
        scope: PolicyScope,
    },
    /// Deny and persist the refusal at the given scope.
    DenyPersist {
        /// Scope at which to persist this refusal.
        scope: PolicyScope,
    },
}

impl Decision {
    /// Whether this decision permits the invocation to run.
    pub fn is_allow(&self) -> bool {
        matches!(self, Decision::Allow | Decision::AllowPersist { .. })
    }
}

/// Why a particular [`PolicyOutcome`] was reached. Surfaced to the agent (on
/// deny) and recorded in the audit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutcomeReason {
    /// Matched a static allowlist pattern.
    Allowlisted {
        /// The pattern that matched.
        pattern: String,
    },
    /// No allowlist entry matched.
    NotAllowlisted,
    /// The invocation contained a shell wrapper / metacharacters not covered by
    /// any allowlist pattern.
    ShellInjectionGuard {
        /// Short description of the offending construct.
        detail: String,
    },
    /// The requesting peer could not be verified.
    UnverifiedPeer,
    /// A front-end flag was rejected (e.g. `sudo -E`).
    RejectedFrontEndFlag {
        /// The flag that was rejected.
        flag: String,
    },
}

impl OutcomeReason {
    /// A one-line message suitable for the agent's stderr on deny.
    pub fn deny_message(&self, allow_dynamic: bool) -> String {
        let base = match self {
            OutcomeReason::NotAllowlisted => {
                "command is not in the allowed sudo command list".to_string()
            }
            OutcomeReason::ShellInjectionGuard { detail } => {
                format!("refused shell wrapper / metacharacters ({detail})")
            }
            OutcomeReason::UnverifiedPeer => "requester identity could not be verified".to_string(),
            OutcomeReason::RejectedFrontEndFlag { flag } => {
                format!("sudo flag '{flag}' is not permitted")
            }
            OutcomeReason::Allowlisted { .. } => "allowed".to_string(),
        };
        if allow_dynamic && self.is_requestable() {
            format!("{base}. Use 'ah agent request-sudo' to request it.")
        } else {
            base
        }
    }

    /// Whether a deny for this reason could be lifted by a dynamic request.
    fn is_requestable(&self) -> bool {
        matches!(self, OutcomeReason::NotAllowlisted)
    }
}

/// The result of evaluating an invocation against static policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyOutcome {
    /// Pre-approved; run immediately without prompting.
    Allow {
        /// Why it was allowed.
        reason: OutcomeReason,
    },
    /// Not pre-approved but eligible for a dynamic approval request.
    Escalate {
        /// Why it could not be auto-approved.
        reason: OutcomeReason,
    },
    /// Refused outright; not eligible for a dynamic request.
    Deny {
        /// Why it was denied.
        reason: OutcomeReason,
    },
}
