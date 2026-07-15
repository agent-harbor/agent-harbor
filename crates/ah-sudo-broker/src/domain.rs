// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Domain-egress payload + grant-application seam for the consolidated broker.
//!
//! The egress (network-domain) vertical rides the SAME per-session broker socket
//! as the sudo vertical (see [`crate::transport::RequestKind`]). It reuses the
//! generic approval bus ([`ApprovalDecider`](crate::ApprovalDecider) /
//! [`PendingRegistry`](crate::PendingRegistry)) verbatim — the only
//! egress-specific pieces are:
//!
//! - [`DomainApprovalRequest`] — the approval-bus payload (the analog of
//!   [`SudoApprovalRequest`](crate::SudoApprovalRequest), minus the OS-credential
//!   fields a domain grant does not need, carrying the requested `host`);
//! - [`normalize_host`] — the host validator run before a request reaches the
//!   resolver control channel;
//! - [`EgressGrantSink`] — the seam an approved grant is applied through (the
//!   concrete resolver-control-socket writer lives in the wiring layer so this
//!   crate stays free of the sandbox/resolver dependency).
//!
//! These types are pure (serde + a trait) and therefore cross-platform; the
//! unix-only server that consumes them lives in [`crate::server`].

use serde::{Deserialize, Serialize};

use crate::PeerIdentity;
use crate::approval::ApprovalRequest;

/// A request surfaced on the approval bus for a not-yet-allowlisted network
/// domain. The egress analog of [`SudoApprovalRequest`](crate::SudoApprovalRequest):
/// it drops the `run_as`/`armed` OS-credential fields (a domain grant needs no OS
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

/// The seam the broker applies an approved egress grant through. Kept as a trait
/// so the production control-socket writer, a test-recording sink, and (later) a
/// REST/supervisor bridge are all interchangeable — the broker only ever holds a
/// `dyn EgressGrantSink`. Keeping the trait here (rather than the concrete
/// resolver-control-socket writer) keeps this crate free of the sandbox/resolver
/// dependency; the concrete [`ControlSocketGrantSink`] lives in the wiring layer.
///
/// Fail-closed contract: a sink that cannot apply the grant returns `Err`; the
/// broker then denies the request rather than telling the agent egress is open
/// when it is not.
///
/// [`ControlSocketGrantSink`]: https://docs.rs/ah-egress-broker
pub trait EgressGrantSink: Send + Sync {
    /// Open egress to `host` (already normalized). Returns `Err` if the grant
    /// could not be applied.
    fn grant(&self, host: &str) -> std::io::Result<()>;
}

/// A grant sink that records every granted host, for tests and for the focused
/// broker/approval-bus proof (request → pending → resolve → grant applied).
#[derive(Default)]
pub struct RecordingGrantSink {
    granted: std::sync::Mutex<Vec<String>>,
    /// When `true`, `grant` returns an error (to exercise the broker's
    /// fail-closed path when grant application fails).
    fail: bool,
}

impl RecordingGrantSink {
    /// A sink that records grants and always succeeds.
    pub fn new() -> Self {
        Self::default()
    }

    /// A sink whose `grant` always fails (to prove the broker denies when the
    /// grant cannot be applied).
    pub fn failing() -> Self {
        Self {
            granted: std::sync::Mutex::new(Vec::new()),
            fail: true,
        }
    }

    /// Snapshot of the hosts granted so far, in order.
    pub fn granted(&self) -> Vec<String> {
        self.granted.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl EgressGrantSink for RecordingGrantSink {
    fn grant(&self, host: &str) -> std::io::Result<()> {
        if self.fail {
            return Err(std::io::Error::other("grant sink configured to fail"));
        }
        self.granted.lock().unwrap_or_else(|e| e.into_inner()).push(host.to_string());
        Ok(())
    }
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

    #[test]
    fn recording_sink_captures_grants() {
        let sink = RecordingGrantSink::new();
        sink.grant("api.example.com").unwrap();
        sink.grant("cdn.example.net").unwrap();
        assert_eq!(sink.granted(), vec!["api.example.com", "cdn.example.net"]);
    }

    #[test]
    fn failing_sink_errs() {
        let sink = RecordingGrantSink::failing();
        assert!(sink.grant("x.test").is_err());
        assert!(sink.granted().is_empty());
    }
}
