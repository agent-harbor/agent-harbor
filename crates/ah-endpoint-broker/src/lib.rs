// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # Authenticated endpoint brokers (Sensitive Data Sources SDS10)
//!
//! An endpoint source (`[data-sources."endpoint:<name>"]`) hands an agent
//! session a port to a credentialed service, a database or an RPC API, while
//! the credential stays with the harness
//! (`specs/Sensitive-Data-Sources.md` § "Authenticated endpoints",
//! `SDS-AREQ11`). The daemon starts one broker per granted endpoint for each
//! session it launches, **outside** the session's sandbox, and the session
//! gets a secret-free connection URL (`AH_ENDPOINT_<NAME>_URL`). The broker:
//!
//! 1. accepts only the session's own connections: every client presents the
//!    session's capability token (`AH_SESSION_TOKEN`), which the
//!    [`SessionGate`] validates against the session and the grant;
//! 2. authenticates upstream with the credential the harness resolved
//!    ([`Secret`]): a PostgreSQL SCRAM-SHA-256 exchange or password, a bearer
//!    or API-key header for HTTP and gRPC, a client certificate for `tls`;
//! 3. enforces `read-only` by protocol means and `allowed-operations` per
//!    statement or call ([`policy::OperationPolicy`]); an operation outside
//!    the allowlist goes to a human through [`SessionGate::approve`] when the
//!    endpoint allows dynamic requests, and anything unanswered fails closed;
//! 4. counts rows and bytes against the session's budget
//!    ([`budget::EndpointLedger`]) and records every statement or call through
//!    [`SessionGate::audit`];
//! 5. adds the endpoint to the session's governing set on its first use
//!    ([`SessionGate::first_use`]), since query results flow into the
//!    conversation.
//!
//! The protocol brokers are [`pg`] (PostgreSQL frontend/backend protocol v3),
//! [`http`] (HTTP/1.1, HTTP/2 and gRPC) and [`tls`] (an opaque stream with a
//! client certificate). The crate opens sockets and speaks the protocols, but
//! holds no policy of its own beyond what the [`ah_config_types`] endpoint
//! definition says: who may connect, what is recorded and who approves is the
//! embedder's [`SessionGate`].
//!
//! ## Trust boundary
//!
//! The agent is untrusted: everything it sends is parsed defensively, an
//! unparsable statement is refused, and nothing it sends can choose the
//! upstream, the credential or a connection parameter that weakens the
//! read-only guard. The credential never leaves the broker: not in the URL,
//! not in an error message, not in a log line or an audit record.

pub mod broker;
pub mod budget;
pub mod gate;
pub mod http;
pub mod pg;
pub mod policy;
pub mod secret;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod tls;
mod tls_client;

pub use broker::{BrokerError, BrokerHandle, BrokerOptions, EndpointBroker};
pub use gate::{ApprovalOutcome, ApprovalRequest, AuditEvent, AuditKind, GateRefusal, SessionGate};
pub use secret::Secret;

/// The scheme a session uses to present its capability token to a broker
/// (in an `Authorization` header for HTTP and gRPC, and as the first line of
/// a `tls` stream). For PostgreSQL the token is the connection's password.
pub const SESSION_TOKEN_SCHEME: &str = "AhSessionToken";
