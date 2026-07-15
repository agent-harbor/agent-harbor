// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **egress-broker wiring bridge** (EG0/EG2a): the thin, sandbox-aware layer
//! that lets the consolidated per-session broker apply an approved network-domain
//! grant. Since EG2a the domain (egress) vertical no longer has a separate broker
//! or socket: domain requests ride the SAME `ah-sudo-broker` socket as sudo
//! requests, distinguished by [`ah_sudo_broker::RequestKind`]. What remains here
//! is only the parts that need the sandbox/resolver dependency (which the
//! transport-only `ah-sudo-broker` crate deliberately avoids):
//!
//! - [`ControlSocketGrantSink`] — the production [`EgressGrantSink`] that applies
//!   a grant by sending an
//!   [`AddHost`](sandbox_proto::ResolverControlMessage::AddHost)
//!   control message to the in-netns filtering resolver;
//! - [`request_domain`] — the `ah agent request-domain` client, which sends a
//!   [`RequestKind::Domain`](ah_sudo_broker::RequestKind) over the one broker
//!   socket (named by `AH_SUDO_SOCKET`) and blocks until a human decides.
//!
//! The approval-bus + payload types ([`DomainApprovalRequest`], [`EgressGrantSink`],
//! [`normalize_host`], [`PendingRegistry`], …) live in `ah-sudo-broker` and are
//! re-exported here so downstream code keeps one `ah_egress_broker::` import
//! surface.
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

// Re-export the reusable approval bus + the domain payload/grant-seam types
// (which now live in `ah-sudo-broker`) so downstream code has one import surface.
// On Windows these come from `ah-sudo-broker`'s `not_unix_stubs`.
pub use ah_sudo_broker::{
    ApprovalDecider, ApprovalOutcome, ApprovalRequest, Decision, DomainApprovalRequest,
    DomainRequest, EgressGrantSink, Gate, MockDecider, PeerIdentity, PendingRegistry, PolicyScope,
    RecordingGrantSink, RequestIdSource, RequestKind, SOCKET_ENV, normalize_host,
};

#[cfg(unix)]
pub use client::{GrantResult, request_domain};
#[cfg(unix)]
pub use grant::ControlSocketGrantSink;
