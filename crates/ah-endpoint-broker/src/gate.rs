// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The broker's view of the session it serves: who may connect, where
//! records go, and who approves a dynamic operation. The daemon implements
//! it over its token issuer, session rows, policy decision log and Approval
//! Bus (`ah-rest-server`'s `endpoint_brokers`).

use async_trait::async_trait;
use serde::Serialize;

/// A refusal by the gate, with a stable code and a message that may be shown
/// to the agent. Neither may contain a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRefusal {
    /// A stable code (`data-auth-required`, `data-source-not-granted`,
    /// `disjoint-data-source-policy`, `audit-unavailable`, …).
    pub code: &'static str,
    pub message: String,
}

impl GateRefusal {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for GateRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// A request for a human to approve one operation outside the endpoint's
/// allowlist (`allow-dynamic = true`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    /// `endpoint:<name>`.
    pub source: String,
    /// `postgres`, `http`, `grpc`.
    pub protocol: &'static str,
    /// The operation's canonical text, as the allowlist would match it.
    pub operation: String,
    /// Whether the broker classified it as read-only.
    pub read_only: bool,
}

/// What a human answered, or why no answer came. Everything but
/// [`Self::Approved`] refuses the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    /// Approved; with `for_session`, the same operation is admitted for the
    /// rest of the session without asking again.
    Approved {
        for_session: bool,
    },
    Denied,
    /// Nobody answered in time: fails closed.
    TimedOut,
    /// The approval surface could not be reached: fails closed.
    Unavailable,
}

impl ApprovalOutcome {
    /// The audit spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved { for_session: false } => "approved",
            Self::Approved { for_session: true } => "approved-for-session",
            Self::Denied => "denied",
            Self::TimedOut => "timed-out",
            Self::Unavailable => "unavailable",
        }
    }
}

/// What an audit event records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuditKind {
    /// A connection was accepted or refused.
    Connection,
    /// One statement or call was admitted or refused (written **before** an
    /// admitted operation is forwarded; when it cannot be written, the
    /// operation is refused).
    Operation,
    /// The rows and bytes one exchange returned (written after the fact).
    Usage,
}

/// One record for the audit log. It names operations by their shape and a
/// digest, never by their literal values, and never carries a credential or
/// a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEvent {
    pub kind: AuditKind,
    /// `endpoint:<name>`.
    pub source: String,
    pub protocol: &'static str,
    /// Whether the operation or connection was admitted.
    pub admitted: bool,
    /// A stable reason code (`allowlisted`, `approved`, `read-only`,
    /// `unparsable`, `multiple-statements`, `budget-exhausted`, …).
    pub reason: &'static str,
    /// The operation's shape: for SQL, its canonical text with every literal
    /// replaced by `?`; for HTTP, `METHOD /path` without the query; for
    /// gRPC, the method path. At most [`MAX_AUDITED_SHAPE`] characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    /// SHA-256 of the operation's full canonical text, in hex, so two
    /// records of the same operation can be matched without storing it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The approval outcome, when one was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<&'static str>,
    /// Rows returned (usage records of row-counting protocols).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    /// Bytes returned (usage records), or relayed (a `tls` connection).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
}

/// The longest operation shape an audit record carries.
pub const MAX_AUDITED_SHAPE: usize = 512;

impl AuditEvent {
    /// A record with no operation, counts or approval.
    pub fn new(
        kind: AuditKind,
        source: &str,
        protocol: &'static str,
        admitted: bool,
        reason: &'static str,
    ) -> Self {
        Self {
            kind,
            source: source.to_string(),
            protocol,
            admitted,
            reason,
            shape: None,
            digest: None,
            approval: None,
            rows: None,
            bytes: None,
        }
    }

    /// The same record naming an operation by its shape and its canonical
    /// text's digest.
    pub fn with_operation(mut self, shape: &str, canonical: &str) -> Self {
        let mut shape: String = shape.chars().take(MAX_AUDITED_SHAPE).collect();
        if shape.len() < canonical.len() && shape.chars().count() == MAX_AUDITED_SHAPE {
            shape.push('…');
        }
        self.shape = Some(shape);
        self.digest = Some(operation_digest(canonical));
        self
    }
}

/// SHA-256 of an operation's canonical text, in hex.
pub fn operation_digest(canonical: &str) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(canonical.as_bytes()))
}

/// The session a broker serves, as the embedder sees it.
#[async_trait]
pub trait SessionGate: Send + Sync + 'static {
    /// Admit a client presenting `token`: it must be a live capability token
    /// of this broker's session that lists this endpoint, and the session
    /// must be allowed to use it (its LLM governance). Called for every
    /// connection (and every HTTP request whose token the connection has not
    /// presented before).
    async fn authenticate(&self, token: &str) -> Result<(), GateRefusal>;

    /// Record the endpoint in the session's governing set before its first
    /// operation is forwarded. The broker calls it until it succeeds once;
    /// a refusal refuses the operation.
    async fn first_use(&self) -> Result<(), GateRefusal>;

    /// Append one audit record. An operation whose decision record cannot
    /// be written is not forwarded.
    async fn audit(&self, event: &AuditEvent) -> Result<(), GateRefusal>;

    /// Ask a human to approve one operation, waiting at most the embedder's
    /// timeout. Any answer but approval refuses it.
    async fn approve(&self, request: &ApprovalRequest) -> ApprovalOutcome;
}
