// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executable form of the Active Proxy M0 architecture decision.
//!
//! The contract makes accidental architecture drift reviewable before the
//! production response path exists. It is intentionally about boundaries and
//! ownership; provider-neutral item and wire message shapes are deferred to
//! their owning milestones.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unit at which an external correction plugin may be invoked.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvocationGranularity {
    /// One provider-neutral item after every relevant transport fragment has
    /// been assembled.
    CompleteLogicalItem,
    /// A transport frame such as one SSE event or WebSocket frame.
    TransportFrame,
    /// A provider argument/content delta.
    ProviderDelta,
    /// An individual model token.
    Token,
}

/// Stable external extension boundary selected for Active Proxy v1.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportContract {
    /// A dedicated, versioned, any-language subprocess ABI.
    DedicatedSubprocessAbi,
    /// The existing UI-oriented plugin protocol.
    SharedUiPluginProtocol,
    /// An embedded language runtime as the primary ABI.
    EmbeddedScriptingRuntime,
}

/// Lifetime and placement of an Active Proxy plugin runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeBoundary {
    /// One prewarmed, persistent plugin child per selected plugin and agent
    /// session, supervised by the foreground proxy's in-process PluginHost.
    PersistentPerPluginPerSessionSubprocess,
    /// A new process for each logical item.
    ProcessPerItem,
    /// Arbitrary plugin code loaded into the proxy address space.
    InProcessExtension,
}

/// Owner of proposal validation, composition, and provider encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransactionOwnership {
    /// The host applies typed proposals, validates the complete transaction,
    /// and encodes the single committed or original item.
    HostOwnedAtomicTransaction,
    /// Plugins directly emit provider-native downstream bytes.
    PluginOwnedProviderEncoding,
}

/// Response-data route after the immutable launch plan has been resolved.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseDataPath {
    /// One direct bounded proxy-to-child channel for each selected plugin.
    DirectPerPluginChannel,
    /// A daemon or global plugin-manager queue shared by plugin types.
    CentralManagerQueue,
    /// The daemon-owned UI PluginHost and protocol.
    DaemonUiHost,
}

/// Security meaning of the native process boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessTrust {
    /// Process separation contains ordinary crashes; sandbox and explicit
    /// capabilities are still required to constrain authority.
    CrashContainmentNotSandbox,
    /// A subprocess is assumed hermetic without OS enforcement.
    SubprocessIsSecuritySandbox,
}

/// Normative Active Proxy v1 boundary decisions frozen by M0.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchitectureContract {
    pub invocation: InvocationGranularity,
    pub transport: TransportContract,
    pub runtime: RuntimeBoundary,
    pub transaction_owner: TransactionOwnership,
    pub response_data_path: ResponseDataPath,
    pub process_trust: ProcessTrust,
    /// Active Proxy packages use the common Extras/Marketplace management
    /// plane rather than a correction-specific installer or updater.
    pub unified_extras_management_plane: bool,
    /// Child startup and protocol negotiation happen during session
    /// preparation, outside the first eligible response's critical path.
    pub prewarm_during_session_preparation: bool,
}

impl ArchitectureContract {
    /// Returns the only architecture accepted for Active Proxy v1.
    #[must_use]
    pub const fn v1() -> Self {
        Self {
            invocation: InvocationGranularity::CompleteLogicalItem,
            transport: TransportContract::DedicatedSubprocessAbi,
            runtime: RuntimeBoundary::PersistentPerPluginPerSessionSubprocess,
            transaction_owner: TransactionOwnership::HostOwnedAtomicTransaction,
            response_data_path: ResponseDataPath::DirectPerPluginChannel,
            process_trust: ProcessTrust::CrashContainmentNotSandbox,
            unified_extras_management_plane: true,
            prewarm_during_session_preparation: true,
        }
    }

    /// Rejects an architectural proposal that conflicts with the M0 decision.
    ///
    /// This is deliberately stricter than feature negotiation. Changing one of
    /// these fields requires a new ADR, not a runtime fallback.
    pub fn validate(&self) -> Result<(), ArchitectureError> {
        if self.invocation != InvocationGranularity::CompleteLogicalItem {
            return Err(ArchitectureError::IncompleteInvocation(self.invocation));
        }
        if self.transport != TransportContract::DedicatedSubprocessAbi {
            return Err(ArchitectureError::WrongTransport(self.transport));
        }
        if self.runtime != RuntimeBoundary::PersistentPerPluginPerSessionSubprocess {
            return Err(ArchitectureError::WrongRuntime(self.runtime));
        }
        if self.transaction_owner != TransactionOwnership::HostOwnedAtomicTransaction {
            return Err(ArchitectureError::WrongTransactionOwner(
                self.transaction_owner,
            ));
        }
        if self.response_data_path != ResponseDataPath::DirectPerPluginChannel {
            return Err(ArchitectureError::WrongDataPath(self.response_data_path));
        }
        if self.process_trust != ProcessTrust::CrashContainmentNotSandbox {
            return Err(ArchitectureError::UnsafeProcessTrust(self.process_trust));
        }
        if !self.unified_extras_management_plane {
            return Err(ArchitectureError::ParallelManagementPlane);
        }
        if !self.prewarm_during_session_preparation {
            return Err(ArchitectureError::ColdStartOnResponsePath);
        }
        Ok(())
    }
}

impl Default for ArchitectureContract {
    fn default() -> Self {
        Self::v1()
    }
}

/// A contradiction between a proposed architecture and the accepted M0 ADR.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum ArchitectureError {
    #[error("plugins may be invoked only for complete logical items, not {0:?}")]
    IncompleteInvocation(InvocationGranularity),
    #[error("Active Proxy v1 requires the dedicated subprocess ABI, not {0:?}")]
    WrongTransport(TransportContract),
    #[error("Active Proxy v1 requires persistent per-plugin, per-session children, not {0:?}")]
    WrongRuntime(RuntimeBoundary),
    #[error("the host must own validation, atomic commit, and encoding, not {0:?}")]
    WrongTransactionOwner(TransactionOwnership),
    #[error("response data must use direct per-plugin channels, not {0:?}")]
    WrongDataPath(ResponseDataPath),
    #[error("a native subprocess contains crashes but is not a security sandbox: {0:?}")]
    UnsafeProcessTrust(ProcessTrust),
    #[error("Active Proxy packages must use the common Extras management plane")]
    ParallelManagementPlane,
    #[error("plugin startup and handshake must be prewarmed during session preparation")]
    ColdStartOnResponsePath,
    #[error("normative document {document} is missing required clause: {clause}")]
    MissingNormativeClause {
        document: &'static str,
        clause: &'static str,
    },
}

/// Ensures the human-readable specification and ADR retain the frozen M0
/// decisions represented by [`ArchitectureContract`].
///
/// Exact clauses are used on purpose. A semantic decision edit must update the
/// executable contract and tests in the same review instead of silently
/// weakening a keyword-based check.
pub fn validate_normative_documents(spec: &str, adr: &str) -> Result<(), ArchitectureError> {
    const SPEC_CLAUSES: &[&str] = &[
        "The stable extension boundary is a complete provider-neutral logical item, not provider wire bytes or token deltas.",
        "The external v1 ABI is a dedicated Active Proxy protocol.",
        "Active Proxy item evaluation MUST NOT be multiplexed through the daemon's host",
        "A process boundary contains crashes but does not make code trustworthy.",
        "No general scripting engine is embedded in the proxy for v1.",
        "The off path is the pre-feature response path: it starts no correction process, builds no logical-item buffer, and performs no transform-specific allocation.",
    ];
    const ADR_CLAUSES: &[&str] = &[
        "Status: Accepted",
        "one RPC per complete eligible logical item and never per token, delta, SSE event, or WebSocket frame",
        "A subprocess is a crash-containment boundary, not a security sandbox.",
        "5 ms p95 and 20 ms p99",
        "Python, JavaScript/QuickJS, Lua, or WebAssembly",
        "| Provider/item data |",
        "| Credentials |",
        "| Filesystem |",
        "| Network |",
        "| Processes and executables |",
        "| Clock and randomness |",
        "| Project evidence |",
    ];

    // Markdown paragraphs are routinely reflowed by formatters. Collapse only
    // whitespace so exact wording remains mandatory without making line width
    // part of the architecture contract.
    let normalized_spec = normalize_document_whitespace(spec);
    let normalized_adr = normalize_document_whitespace(adr);
    for &clause in SPEC_CLAUSES {
        if !normalized_spec.contains(clause) {
            return Err(ArchitectureError::MissingNormativeClause {
                document: "Active-Proxy.md",
                clause,
            });
        }
    }
    for &clause in ADR_CLAUSES {
        if !normalized_adr.contains(clause) {
            return Err(ArchitectureError::MissingNormativeClause {
                document: "Active-Proxy-Subprocess-ADR.md",
                clause,
            });
        }
    }
    Ok(())
}

fn normalize_document_whitespace(document: &str) -> String {
    document.split_whitespace().collect::<Vec<_>>().join(" ")
}
