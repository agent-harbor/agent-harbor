// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **egress broker** (EG0): a per-session broker that lets an agent request
//! _scoped, auditable, human-approved_ access to a network **domain**, mirroring
//! the [sudo broker](../ah_sudo_broker/index.html) for privileged commands.
//!
//! This is the faithful clone of the sudo pattern, specialized for egress:
//!
//! - The **approval bus is reused verbatim** from `ah-sudo-broker`: the generic
//!   [`ApprovalDecider`] / [`PendingRegistry`] / [`MockDecider`] / [`Gate`] /
//!   [`RequestIdSource`] machinery is transport-agnostic and request-type-generic,
//!   so the only egress-specific payload is [`DomainApprovalRequest`] (the analog
//!   of `SudoApprovalRequest`, minus the OS-credential fields a domain grant does
//!   not need).
//! - The **deny signal already exists**: a non-allowlisted host returns
//!   `NXDOMAIN` from the EX8b in-netns filtering resolver (`sandbox-core`), which
//!   is the "sudo: denied" equivalent — so no PATH shim is needed.
//! - The **grant application** is the one piece sudo lacks an egress analog of:
//!   on approval the broker sends an
//!   [`AddHost`](sandbox_proto::ResolverControlMessage::AddHost)
//!   control message to the resolver (the analog of sudo's `session_store.record`
//!   plus `sudo -v`), which widens the running allowlist so the agent's retried
//!   connection succeeds.
//!
//! See `specs/Public/Sandboxing/Egress-Broker.md` for the design and
//! `specs/Public/Sandboxing/Egress-Broker.milestones.org` for progress.
//!
//! ## Trust boundary
//!
//! The agent is **untrusted**; the broker, the approval surface, and the
//! resolver control channel are **trusted**. The broker never trusts the agent's
//! claim about who it is: it captures the connecting peer's credentials
//! (`SO_PEERCRED` / `getpeereid`) itself and denies an unverifiable peer. The
//! resolver control channel is a capability (an inherited fd the guest never
//! holds), so the guest cannot self-grant egress even if it could reach the
//! broker socket. Every transport/decider error **fails closed** (deny).

#![forbid(unsafe_code)]

// The active transport/server/client implementation is Unix-only: it depends
// on `std::os::unix::net::UnixStream`, `SO_PEERCRED`/`getpeereid` peer
// verification, and mode-0700 socket permissions. The Windows equivalent
// (named pipes + Windows token SIDs) is tracked as a follow-up milestone.
// Until it lands, the Windows build gets the cross-platform request types
// and the re-exported approval-bus surface (which `ah-sudo-broker` already
// stubs on Windows) so downstream crates (`ah-rest-server`, …) compile
// without per-caller cfg-gating.
#[cfg(unix)]
mod client;
#[cfg(unix)]
mod grant;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod transport;

use serde::{Deserialize, Serialize};

// Re-export the reusable approval bus so downstream code has one import
// surface. On Windows these come from `ah-sudo-broker`'s `not_unix_stubs`.
pub use ah_sudo_broker::{
    ApprovalDecider, ApprovalOutcome, ApprovalRequest, Decision, Gate, MockDecider, PeerIdentity,
    PendingRegistry, PolicyScope, RequestIdSource,
};

#[cfg(unix)]
pub use client::{GrantResult, request_domain};
#[cfg(unix)]
pub use grant::{ControlSocketGrantSink, EgressGrantSink, RecordingGrantSink};
#[cfg(unix)]
pub use server::{DomainBroker, DomainBrokerConfig, DomainBrokerContext, handle_connection};
#[cfg(unix)]
pub use transport::{DomainRequest, DomainResponse};

/// The environment variable naming the broker's request socket, exported into the
/// agent's environment when the egress broker is armed. `ah agent request-domain`
/// resolves the broker from this value; unset ⇒ the broker is not armed.
pub const REQUEST_SOCKET_ENV: &str = "AH_NET_REQUEST_SOCKET";

/// The environment variable set to `1` when a session has the egress broker
/// armed (the analog of `AH_SUDO_SESSION_ACTIVE`). Lets the agent detect the
/// feature without inspecting the socket.
pub const SESSION_ACTIVE_ENV: &str = "AH_NET_SESSION_ACTIVE";

/// The environment variable naming the resolver control endpoint the broker's
/// grant application reaches (a control socket / inherited fd). Consumed by the
/// supervisor when wiring [`ControlSocketGrantSink`]; the guest never holds it.
pub const RESOLVER_CONTROL_ENV: &str = "AH_NET_RESOLVER_CONTROL";

/// A request surfaced on the approval bus for a not-yet-allowlisted network
/// domain. The egress analog of `ah_sudo_broker::SudoApprovalRequest`: it drops
/// the `run_as`/`armed` OS-credential fields (a domain grant needs no OS
/// credential) and carries the requested `host` instead of a command.
///
/// `requester` is the **verified** peer identity captured by the transport, never
/// anything the agent self-reports. It is serializable so an out-of-process
/// surface (TUI/WebUI/REST — EG1) can render it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainApprovalRequest {
    /// Monotonically increasing request id (unique within a broker session).
    pub id: u64,
    /// Session identifier for the broker instance.
    pub session_id: String,
    /// Verified credentials of the requesting peer.
    pub requester: PeerIdentity,
    /// The fully-qualified hostname the agent is requesting egress to.
    pub host: String,
    /// Optional human-supplied reason (from `request-domain --reason`).
    pub reason: Option<String>,
    /// Working directory of the requesting process.
    pub cwd: String,
}

impl ApprovalRequest for DomainApprovalRequest {
    fn id(&self) -> u64 {
        self.id
    }
}

/// Normalize a requested hostname for policy + grant: trim, lowercase, and strip
/// a single trailing dot. Returns `None` for an empty/whitespace host or one that
/// contains characters no legitimate DNS name would (whitespace, control chars, a
/// scheme `/`, or a `..` — a cheap guard against a bogus/injected value reaching
/// the resolver control channel).
pub fn normalize_host(raw: &str) -> Option<String> {
    let host = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    // A legitimate hostname (or `*.suffix` wildcard) never contains these.
    if host.contains(|c: char| c.is_whitespace() || c.is_control())
        || host.contains('/')
        || host.contains("..")
    {
        return None;
    }
    Some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_request_is_an_approval_request() {
        let req = DomainApprovalRequest {
            id: 7,
            session_id: "s".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            host: "api.example.com".to_string(),
            reason: Some("mcp server".to_string()),
            cwd: "/tmp".to_string(),
        };
        assert_eq!(req.id(), 7);
    }

    #[test]
    fn normalize_host_accepts_valid_and_rejects_bogus() {
        assert_eq!(
            normalize_host("  API.Example.COM. "),
            Some("api.example.com".to_string())
        );
        assert_eq!(
            normalize_host("*.cdn.example.net"),
            Some("*.cdn.example.net".to_string())
        );
        assert_eq!(normalize_host(""), None);
        assert_eq!(normalize_host("   "), None);
        assert_eq!(normalize_host("bad host"), None);
        assert_eq!(normalize_host("http://evil.com"), None);
        assert_eq!(normalize_host("a..b"), None);
    }
}
