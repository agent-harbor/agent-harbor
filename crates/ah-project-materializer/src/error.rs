// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Errors of the client and the preparer.

use crate::protocol::{Operation, ProtocolError};
use crate::validate::{DestinationError, PlanRefusal};
use std::path::PathBuf;
use std::time::Duration;

/// Everything that can go wrong talking to a materializer or preparing a
/// workspace with one.
#[derive(Debug, thiserror::Error)]
pub enum ProjectMaterializerError {
    /// A protocol version this client does not speak: declared by a
    /// descriptor, carried by a response, or the materializer refused ours.
    #[error(
        "unsupported project materializer protocol version {found} ({context}); supported: {supported:?}"
    )]
    UnsupportedProtocolVersion {
        /// Where the version came from.
        context: String,
        /// The version found (as text: it may not even be a number).
        found: String,
        /// The versions the other side speaks.
        supported: Vec<u32>,
    },
    /// The materializer reports a schema version older than a request needs
    /// (`describe`'s `schema_version`, absent meaning 1): a path-prefix
    /// selection is never sent to a materializer that predates it.
    #[error(
        "materializer {materializer} reports schema version {reported}; {feature} need schema version {needed}"
    )]
    UnsupportedSchemaVersion {
        /// The materializer's name.
        materializer: String,
        /// The schema version it reports.
        reported: u32,
        /// The schema version needed.
        needed: u32,
        /// What needs it.
        feature: String,
    },
    /// The materializer answered with a protocol error.
    #[error("{operation} refused by the materializer: {error}")]
    Refused {
        /// The operation.
        operation: Operation,
        /// Its error.
        error: ProtocolError,
    },
    /// The executable could not be started.
    #[error("cannot start materializer {program}: {message}")]
    Spawn {
        /// argv\[0\].
        program: String,
        /// Why.
        message: String,
    },
    /// The operation did not finish in time; the process was killed.
    #[error("{operation} did not finish within {after:?}; the materializer was killed")]
    Timeout {
        /// The operation.
        operation: Operation,
        /// The limit.
        after: Duration,
    },
    /// The operation was cancelled; the process was killed.
    #[error("{operation} was cancelled; the materializer was killed")]
    Cancelled {
        /// The operation.
        operation: Operation,
    },
    /// The process failed without a protocol response.
    #[error("{operation} failed ({status}) without a protocol response; stderr: {stderr}")]
    Exited {
        /// The operation.
        operation: Operation,
        /// Exit status description.
        status: String,
        /// Its stderr (truncated).
        stderr: String,
    },
    /// The response is not a valid protocol document.
    #[error("{operation} returned an invalid response: {reason}")]
    MalformedResponse {
        /// The operation.
        operation: Operation,
        /// Why.
        reason: String,
    },
    /// The response does not match the published schema.
    #[error("{operation} response violates the protocol schema: {}", errors.join("; "))]
    SchemaViolation {
        /// The operation.
        operation: Operation,
        /// Every violation.
        errors: Vec<String>,
    },
    /// The sandbox an operation runs in could not be set up.
    #[error("cannot run {operation} in the sandbox: {message}")]
    Sandbox {
        /// The operation.
        operation: Operation,
        /// Why.
        message: String,
    },
    /// A pure operation (describe, plan) wrote to its working directory.
    #[error("{operation} must not write, but it created {}", created.join(", "))]
    NotPure {
        /// The operation.
        operation: Operation,
        /// What it created.
        created: Vec<String>,
    },
    /// A snapshot's ID is not the content address of its content.
    #[error(
        "resolution snapshot {claimed} is not content-addressed: its content hashes to {computed}"
    )]
    SnapshotAddressMismatch {
        /// The ID it carries.
        claimed: String,
        /// The address of its content.
        computed: String,
    },
    /// The descriptor's configuration fails the materializer's schema.
    #[error("the materializer configuration is invalid: {}", errors.join("; "))]
    InvalidConfiguration {
        /// Every violation.
        errors: Vec<String>,
    },
    /// The descriptor or materializer needs a capability the preparer does not
    /// grant, or the materializer does not run on this platform.
    #[error("{0}")]
    Unsupported(String),
    /// The plan was refused before anything was written.
    #[error("the plan was refused: {}", refusals.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    PlanRefused {
        /// Every refusal.
        refusals: Vec<PlanRefusal>,
    },
    /// The destination is not acceptable; nothing was invoked.
    #[error(transparent)]
    Destination(#[from] DestinationError),
    /// The materializer's result does not match the authorized plan, or the
    /// destination does not match its result; nothing was published.
    #[error("the materialization does not match the authorized plan: {}", mismatches.join("; "))]
    ResultMismatch {
        /// Every mismatch.
        mismatches: Vec<String>,
    },
    /// The invocation key was used for another plan or destination.
    #[error("invocation key {key} was used for another materialization: {detail}")]
    InvocationKeyConflict {
        /// The key.
        key: String,
        /// What differs.
        detail: String,
    },
    /// The invocation key is not valid.
    #[error("invalid invocation key {0:?}: use 1-128 letters, digits, '.', '_' or '-'")]
    InvalidInvocationKey(String),
    /// A filesystem operation of the preparer failed.
    #[error("{action} {}: {message}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// On what.
        path: PathBuf,
        /// The error.
        message: String,
    },
}

impl ProjectMaterializerError {
    /// An [`Io`](Self::Io) error.
    pub fn io(
        action: &'static str,
        path: impl Into<PathBuf>,
        error: impl std::fmt::Display,
    ) -> Self {
        Self::Io {
            action,
            path: path.into(),
            message: error.to_string(),
        }
    }
}

/// Result alias.
pub type Result<T, E = ProjectMaterializerError> = std::result::Result<T, E>;
