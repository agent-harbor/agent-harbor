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
//!   [`AddHost`](sandbox_core::process::dns_filter::ResolverControlMessage::AddHost)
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

// Unix-only: the current implementation depends on Unix-domain sockets and
// `SO_PEERCRED`/`getpeereid` peer verification (reused from `ah-sudo-broker`).
#![cfg(unix)]
#![forbid(unsafe_code)]

mod client;
mod grant;

// Re-export the reusable approval bus + the domain payload/grant-seam types
// (which now live in `ah-sudo-broker`) so downstream code has one import surface.
pub use ah_sudo_broker::{
    ApprovalDecider, ApprovalOutcome, ApprovalRequest, Decision, DomainApprovalRequest,
    DomainRequest, EgressGrantSink, Gate, MockDecider, PeerIdentity, PendingRegistry, PolicyScope,
    RecordingGrantSink, RequestIdSource, RequestKind, SOCKET_ENV, normalize_host,
};

pub use client::{GrantResult, request_domain};
pub use grant::ControlSocketGrantSink;
