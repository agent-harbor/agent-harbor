// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Policy engine for the configurable sudo broker.
//!
//! This crate is the trusted core that decides whether a privileged invocation
//! made by an (untrusted) agent may run. It mirrors the design in
//! `specs/Sandboxing/Sudo-Broker.md`.
//!
//! The engine is deliberately transport-agnostic: it operates on a normalized
//! [`SudoInvocation`] and returns a [`PolicyOutcome`]. Wiring it to a socket,
//! the approval bus, or the privileged daemon happens in later milestones.
//!
//! Security posture: **deny by default**. The engine parses front-end flags
//! itself (rather than trusting argv shape), canonicalizes the target program,
//! and refuses shell-wrapper injection unless the allowlist pattern explicitly
//! permits it.

// FD passing (`SCM_RIGHTS`), peer-credential capture (`getpeereid`), and
// stdio dup'ing require a small amount of `unsafe`. It is confined to the
// transport/shim/arming modules and each block carries a SAFETY comment;
// everything else stays unsafe-free.
#![deny(unsafe_code)]

// Cross-platform modules — pure logic + host-testable types.
mod approval;
mod audit;
// Domain-egress payload + grant seam (pure serde + a trait), consumed by the
// unix-only `server`. Cross-platform so downstream re-exporters compile on every
// host.
mod domain;
mod parse;
mod policy;
mod store;
// `transport` is unconditional so its wire types (`BrokerRequest`,
// `BrokerResponse`, `FD_COUNT`) are visible to `win_transport` — the
// unix-only serdes/socket helpers inside are gated per-item.
mod transport;

// Unix-only modules — the current M1..M7 implementation depends on Unix
// sockets, `SCM_RIGHTS` FD passing, `getpeereid`, mode-0700 permissions, and
// the POSIX signal machinery. The Windows analogues live under the `win_*`
// modules below and are wired up in a later Sudo-Broker milestone. Until
// that lands, the Windows build gets `unimplemented!()` stubs from
// `not_unix_stubs` (below) that keep the public API surface intact so
// downstream crates (`ah-cli`, `ah-rest-server`, `ah-tui`, …) compile without
// per-caller cfg-gating.
#[cfg(unix)]
mod arming;
#[cfg(unix)]
mod client;
#[cfg(unix)]
mod pty_exec;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod shim;

// Windows support (M8). The peer-verification *logic* (`win_peer`) and the
// elevation-hook + launch-mode *decision* logic are cross-platform pure
// functions (host-testable on Linux); the OS-specific named-pipe transport,
// PATH shims, elevated helper, ConPTY relay, and Detours trampolines are
// `cfg(windows)`-gated inside these modules. The whole module set compiles on
// every host (the Windows-only parts are behind `cfg(windows)` with non-Windows
// stubs) so a Linux build stays green.
mod win_helper;
mod win_hook;
mod win_peer;
mod win_shim;
mod win_transport;

// Non-unix stubs for the unix-only public surface. Every stub has the same
// signature as its Unix counterpart so downstream crates keep compiling; every
// stub errors at runtime (`unsupported`) instead of doing partial work, so a
// caller that actually reaches the broker on Windows gets a clear signal that
// the Windows implementation is not yet available.
#[cfg(not(unix))]
mod not_unix_stubs;

pub use approval::{
    ApprovalDecider, ApprovalOutcome, ApprovalRequest, Gate, GateOutcome, GateReporter,
    MockDecider, PendingChangeHook, PendingRegistry, ReportingDecider, RequestIdSource,
    SudoApprovalRequest,
};
pub use audit::{AuditDecision, AuditEntry, AuditLog, default_audit_path};
pub use domain::{DomainApprovalRequest, EgressGrantSink, RecordingGrantSink, normalize_host};
pub use parse::{ParseError, RawInvocation, parse_invocation};
pub use policy::{PolicyEngine, PolicyError};
pub use store::{SessionStore, UserStore, default_user_store_path};

#[cfg(unix)]
pub use arming::{
    DEFAULT_KEEPALIVE_SECS, Keepalive, invalidate_sudo, real_sudo, refresh_sudo, run_approved,
    validate_sudo,
};
#[cfg(unix)]
pub use client::{GrantResult, request_sudo, run_client};
#[cfg(unix)]
pub use pty_exec::Backend;
#[cfg(unix)]
pub use server::{Broker, BrokerConfig, BrokerContext, DomainWiring, handle_connection};
#[cfg(unix)]
pub use shim::{REAL_SUDO_ENV, SESSION_ACTIVE_ENV, SOCKET_ENV, Shim};
// Wire types are cross-platform (they are pure serde structs); the
// unix-only helpers (`peer_identity`, `recv_request_with_fds`, `send_response`)
// only exist on unix.
pub use transport::{BrokerRequest, BrokerResponse, DomainRequest, FD_COUNT, RequestKind};
#[cfg(unix)]
pub use transport::{
    peer_identity, recv_request_with_fds, recv_response, send_request_with_fds, send_response,
};

#[cfg(not(unix))]
pub use not_unix_stubs::{
    Broker, BrokerConfig, BrokerContext, GrantResult, REAL_SUDO_ENV, SESSION_ACTIVE_ENV,
    SOCKET_ENV, Shim, request_sudo, run_client,
};

// Windows (M8) public surface. The cross-platform peer/SID and hook/launch-mode
// logic is exported unconditionally (host-testable); the OS-specific types are
// exported too (they are stubs on non-Windows but keep one stable API).
pub use win_helper::{ElevatedHelper, HelperLaunchMode, LaunchContext, select_launch_mode};
pub use win_hook::{
    ElevationHookConfig, RewrittenLaunch, install_if_armed, is_elevation_binary,
    rewrite_elevation_launch,
};
pub use win_peer::{
    ADMINISTRATORS_SID, LOCAL_SYSTEM_SID, PeerAuthError, Sid, SidParseError,
    authorize_peer_for_elevation, verify_peer_sid,
};
pub use win_shim::{PIPE_ENV, WinShim};
pub use win_transport::{PIPE_PREFIX, PipeServer, pipe_path_for};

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
        self.command_with_program(&self.program.to_string_lossy())
    }

    /// The bare-name form of the command string: `argv[0]` followed by its
    /// arguments, shell-quoted the same way as
    /// [`canonical_command`](Self::canonical_command). It exists only when
    /// `argv[0]` is a bare program name (no path separator, not `.` or `..`),
    /// i.e. a name found by a PATH lookup. `None` when `argv[0]` names a
    /// location (`./apt-get`, `bin/apt-get`, `/tmp/x/apt-get`) or is missing:
    /// such a program is the file at that location, whatever its file name.
    ///
    /// Bare-name allowlist patterns (`apt-get *`) are matched against this
    /// form, and only after the policy engine has checked that its own PATH
    /// lookup of the name reaches this invocation's `program` through
    /// root-controlled locations (`PolicyEngine::evaluate`).
    ///
    /// The name is `argv[0]` as the requester wrote it, not the file name of
    /// the symlink-resolved `program`: where a command is a symlink to a
    /// multi-call binary (NixOS `echo` -> `coreutils`), `program`'s file name
    /// is the multiplexer's, and `echo *` would never match it.
    pub fn basename_command(&self) -> Option<String> {
        let name = self.argv.first().filter(|name| is_bare_program_name(name))?;
        Some(self.command_with_program(name))
    }

    /// Shared command-string builder: `program_str` followed by `argv[1..]`,
    /// shell-quoted canonically.
    fn command_with_program(&self, program_str: &str) -> String {
        let mut parts: Vec<String> = Vec::with_capacity(self.argv.len());
        parts.push(program_str.to_owned());
        for arg in self.argv.iter().skip(1) {
            parts.push(arg.clone());
        }
        shlex::try_join(parts.iter().map(|s| s.as_str())).unwrap_or_else(|_| parts.join(" "))
    }
}

/// Whether `name` is a bare program name: one non-empty path component with
/// no separator, and not `.` or `..`. `execvp(3)` and `sudo` look such a name
/// up on PATH; any other `argv[0]` (`./x`, `bin/x`, `/abs/x`) names a file
/// relative to the working directory or the root instead.
pub(crate) fn is_bare_program_name(name: &str) -> bool {
    let mut components = std::path::Path::new(name).components();
    !name.chars().any(std::path::is_separator)
        && matches!(
            (components.next(), components.next()),
            (Some(std::path::Component::Normal(_)), None)
        )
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
